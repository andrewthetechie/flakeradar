//! Opening the server's pool: URL spellings, the statement timeout, and the
//! ping that replaces a dead pooled connection.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the connection it just opened misbehaves"
)]

use flakeradar_db::{
    DATABASE_APPLICATION_NAME, DbError, DbSettings, connect, connect_session, is_postgres_url,
};
use flakeradar_test_support::{CapturedLog, TestDb};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

/// The database's URL with `postgresql://` replaced by `scheme://`.
fn with_scheme(url: &str, scheme: &str) -> String {
    url.replacen("postgresql://", &format!("{scheme}://"), 1)
}

/// The `statement_timeout` the server reports for the connection running this.
async fn statement_timeout(db: &impl ConnectionTrait) -> String {
    let row = db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SHOW statement_timeout".to_owned(),
        ))
        .await
        .expect("SHOW runs")
        .expect("SHOW returns a row");
    row.try_get("", "statement_timeout")
        .expect("the setting is text")
}

/// The `application_name` the server reports for the connection running this.
async fn application_name(db: &impl ConnectionTrait) -> String {
    let row = db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SHOW application_name".to_owned(),
        ))
        .await
        .expect("SHOW runs")
        .expect("SHOW returns a row");
    row.try_get("", "application_name")
        .expect("the setting is text")
}

#[tokio::test]
async fn connect_accepts_every_documented_postgres_url() {
    let db = TestDb::new().await.expect("a migrated test database");
    for scheme in ["postgresql", "postgres"] {
        let url = with_scheme(db.url(), scheme);
        let server = connect(&url, DbSettings::default())
            .await
            .expect("the URL opens a pool");
        let row = server
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT 1 AS one".to_owned(),
            ))
            .await
            .expect("a query runs")
            .expect("a row comes back");
        assert_eq!(row.try_get::<i32>("", "one").ok(), Some(1), "{scheme}");
    }
}

/// URLs that name another database, or a driver suffix on the PostgreSQL scheme.
const REFUSED_URLS: [&str; 4] = [
    "sqlite:///./flakeradar.db",
    "postgresql+asyncpg://u:p@h:5432/d",
    "postgresql+psycopg://u:p@h:5432/d",
    "",
];

#[test]
fn only_the_postgresql_and_postgres_schemes_are_postgres_urls() {
    assert!(is_postgres_url("postgresql://u:p@h:5432/d"));
    assert!(is_postgres_url("postgres://u:p@h:5432/d"));
    for url in REFUSED_URLS {
        assert!(!is_postgres_url(url), "{url:?}");
    }
}

#[tokio::test]
async fn connect_refuses_a_url_that_is_not_postgres() {
    for url in REFUSED_URLS {
        let error = connect(url, DbSettings::default()).await.expect_err(url);
        assert!(matches!(error, DbError::NotPostgres), "{url:?}");
        let error = connect_session(url, DbSettings::default())
            .await
            .expect_err(url);
        assert!(matches!(error, DbError::NotPostgres), "{url:?}");
    }
}

#[tokio::test]
async fn connect_applies_the_statement_timeout_to_every_connection() {
    let db = TestDb::new().await.expect("a migrated test database");
    let server = connect(
        db.url(),
        DbSettings::new(7.0).expect("seven seconds is a valid timeout"),
    )
    .await
    .expect("the pool opens");

    // Three queries at once borrow three different connections, so this proves
    // the setting reaches each connection, not just the first.
    let (a, b, c) = tokio::join!(
        statement_timeout(&server),
        statement_timeout(&server),
        statement_timeout(&server)
    );
    let timeouts: [&str; 3] = [&a, &b, &c];
    assert_eq!(timeouts, ["7s"; 3]);
}

#[tokio::test]
async fn connect_replaces_a_connection_that_died_while_idle() {
    let db = TestDb::new().await.expect("a migrated test database");
    // Open the pool's only connection, then kill every other backend of this
    // database, so the pooled connection is dead when it is next borrowed.
    assert_eq!(statement_timeout(db.connection()).await, "30s");
    db.connection()
        .execute_unprepared(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
        )
        .await
        .expect("the other backends are terminated");

    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT 1 AS one".to_owned(),
        ))
        .await
        .expect("the pool pings and reconnects")
        .expect("a row comes back");
    assert_eq!(row.try_get::<i32>("", "one").ok(), Some(1));
}

#[tokio::test]
async fn a_read_writes_no_statement_line_at_info() {
    let db = TestDb::new().await.expect("a migrated test database");
    let pool = connect(db.url(), DbSettings::default())
        .await
        .expect("the URL opens a pool");
    // The subscriber is installed after the fixture's own pool, so the lines it
    // records are the ones this read writes. Its default level is `INFO`, which is
    // what `RUST_LOG` unnamed gives the server.
    let log = CapturedLog::install();
    let row = pool
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT 1 AS one".to_owned(),
        ))
        .await
        .expect("a query runs")
        .expect("a row comes back");
    assert_eq!(row.try_get::<i32>("", "one").ok(), Some(1));
    let lines = log.lines();
    assert!(
        !lines.contains("sqlx::query"),
        "the default log carries a statement line: {lines}"
    );
}

#[tokio::test]
async fn connect_names_every_connection_flakeradar_over_the_url() {
    let db = TestDb::new().await.expect("a migrated test database");
    let url = format!("{}?application_name=from-the-url", db.url());
    let pool = connect(&url, DbSettings::default())
        .await
        .expect("the pool opens with an application name in its URL");
    assert_eq!(application_name(&pool).await, DATABASE_APPLICATION_NAME);
    let session = connect_session(&url, DbSettings::default())
        .await
        .expect("the lock session opens with an application name in its URL");
    assert_eq!(application_name(&session).await, DATABASE_APPLICATION_NAME);
}

#[tokio::test]
async fn a_postgres_url_that_cannot_be_parsed_is_refused_without_its_password() {
    let url = "postgresql://flakeradar:hunter2@[not-a-host/flakeradar";
    for error in [
        connect(url, DbSettings::default()).await.expect_err("pool"),
        connect_session(url, DbSettings::default())
            .await
            .expect_err("session"),
    ] {
        assert!(matches!(error, DbError::UnusableUrl { .. }), "{error}");
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }
}
