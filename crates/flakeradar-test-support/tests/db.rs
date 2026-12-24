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

/// PostgreSQL protocol version 3.0, as a `StartupMessage` carries it.
const PROTOCOL_VERSION_3_0: u32 = 196_608;

/// The database name in `url`, without its query string.
fn database_name(url: &str) -> String {
    let rest = url.split_once("://").expect("a URL has a scheme").1;
    let tail = rest.split_once('/').expect("a URL names a database").1;
    tail.split(['?', '#'])
        .next()
        .expect("a split yields one part")
        .to_owned()
}

/// The user and `host:port` in `url`, for a raw startup packet.
fn url_parts(url: &str) -> (String, String) {
    let rest = url.split_once("://").expect("a URL has a scheme").1;
    let authority = rest.split('/').next().expect("a URL has an authority");
    let (userinfo, host_port) = authority
        .rsplit_once('@')
        .map_or(("", authority), |(userinfo, host)| (userinfo, host));
    let user = userinfo
        .split_once(':')
        .map_or(userinfo, |(user, _password)| user);
    (user.to_owned(), host_port.to_owned())
}

/// Whether database `name` exists on the server `maintenance_url` names.
fn database_exists(maintenance_url: &str, name: &str) -> bool {
    let name = name.to_owned();
    block_on_db(maintenance_url, move |connection| async move {
        let statement = Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT 1 FROM pg_database WHERE datname = $1",
            [name.into()],
        );
        let row = connection.query_one_raw(statement).await?;
        Ok(row.is_some())
    })
    .expect("the maintenance database answers")
}

/// Drops the test database while a connection is mid-handshake.
///
/// A PostgreSQL backend that is still starting does not answer the barrier
/// `DROP DATABASE` waits on. A cleanup that blocks the test runtime before the
/// runtime stops its tasks therefore waits for the statement timeout and leaves
/// the database behind.
#[test]
fn a_database_is_removed_when_a_connection_is_mid_handshake_as_the_runtime_stops() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime builds");
    let (maintenance_url, database) = runtime.block_on(async {
        let db = TestDb::new().await.expect("a test database");
        let maintenance_url = db.maintenance_url().to_owned();
        let database = database_name(db.url());
        let (user, address) = url_parts(db.url());
        let (sent, received) = tokio::sync::oneshot::channel();
        let name = database.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt as _;

            let mut socket = tokio::net::TcpStream::connect(address)
                .await
                .expect("the database server accepts a connection");
            let mut fields = Vec::new();
            fields.extend_from_slice(b"user\0");
            fields.extend_from_slice(user.as_bytes());
            fields.extend_from_slice(b"\0database\0");
            fields.extend_from_slice(name.as_bytes());
            fields.push(0);
            fields.push(0);
            let length =
                u32::try_from(fields.len() + 8).expect("the startup packet fits a u32 length");
            let mut packet = Vec::with_capacity(fields.len() + 8);
            packet.extend_from_slice(&length.to_be_bytes());
            packet.extend_from_slice(&PROTOCOL_VERSION_3_0.to_be_bytes());
            packet.extend_from_slice(&fields);
            socket
                .write_all(&packet)
                .await
                .expect("the startup packet is written");
            sent.send(())
                .expect("the test waits for the startup packet");
            std::future::pending::<()>().await;
        });
        received
            .await
            .expect("the connection sent its startup packet");
        drop(db);
        (maintenance_url, database)
    });
    drop(runtime);
    assert!(
        !database_exists(&maintenance_url, &database),
        "dropping TestDb left {database} behind after a connection was mid-handshake at runtime shutdown"
    );
}

/// Drops the test database from outside a runtime context.
#[test]
fn a_database_dropped_outside_a_runtime_is_removed() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime builds");
    let db = runtime.block_on(async { TestDb::new().await.expect("a test database") });
    let maintenance_url = db.maintenance_url().to_owned();
    let database = database_name(db.url());
    drop(db);
    assert!(
        !database_exists(&maintenance_url, &database),
        "dropping TestDb outside a runtime left {database} behind"
    );
    drop(runtime);
}

/// Set in the child process of the test below to the role it logs in as.
const REFUSED_ROLE: &str = "FLAKERADAR_DB_TEST_ROLE";

/// What the child prints before the name of the database it dropped.
const DROPPED: &str = "dropped: ";

/// Runs `sql` on the database `url` names.
fn run_sql(url: &str, sql: String) {
    block_on_db(url, |connection| async move {
        connection.execute_unprepared(&sql).await?;
        Ok(())
    })
    .expect("the statement runs");
}

/// The child's side: drops a `TestDb` whose role may no longer log in.
fn drop_with_a_refused_login(role: &str) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime builds");
    let db = runtime.block_on(async { TestDb::new().await.expect("a test database") });
    let database = database_name(db.url());
    run_sql(db.maintenance_url(), format!("ALTER ROLE {role} NOLOGIN"));
    drop(db);
    // Waits for the cleanup, which runs on this runtime's blocking pool.
    drop(runtime);
    std::io::Write::write_fmt(
        &mut std::io::stdout(),
        format_args!("{DROPPED}{database}\n"),
    )
    .expect("stdout takes the name");
}

/// A cleanup the server refuses is given up: the drop returns without a panic
/// and the database stays for someone to remove.
#[test]
fn a_cleanup_the_server_refuses_leaves_the_database_and_does_not_panic() {
    if let Ok(role) = std::env::var(REFUSED_ROLE) {
        drop_with_a_refused_login(&role);
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime builds");
    let db = runtime.block_on(async { TestDb::new().await.expect("a test database") });
    let maintenance_url = db.maintenance_url().to_owned();
    let role = format!("refused_cleanup_{}", std::process::id());
    run_sql(
        &maintenance_url,
        format!("CREATE ROLE {role} SUPERUSER LOGIN PASSWORD '{role}'"),
    );
    let (_, address) = url_parts(db.url());
    let server_url = format!(
        "postgresql://{role}:{role}@{address}/{}",
        database_name(db.url())
    );

    let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "a_cleanup_the_server_refuses_leaves_the_database_and_does_not_panic",
            "--exact",
            "--nocapture",
        ])
        .env(REFUSED_ROLE, &role)
        .env("FLAKERADAR_TEST_DATABASE_URL", server_url)
        .output()
        .expect("the child runs");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let left = text
        .lines()
        .find_map(|line| line.split_once(DROPPED).map(|(_, name)| name.to_owned()));
    let stayed = left
        .as_deref()
        .is_some_and(|name| database_exists(&maintenance_url, name));

    // The role and what it made go before anything is asserted.
    if let Some(name) = &left {
        run_sql(
            &maintenance_url,
            format!("DROP DATABASE IF EXISTS \"{name}\""),
        );
    }
    run_sql(&maintenance_url, format!("DROP ROLE {role}"));
    assert!(output.status.success(), "{text}");
    assert!(
        stayed,
        "the refused cleanup removed or never named it: {text}"
    );
}
