//! The migration set and the foreign-database check that runs before it.
//!
//! A `FlakeRadar` database is created by [`run_migrations`]: it takes the
//! advisory lock, refuses a database whose tables it did not create, then applies
//! [`MIGRATIONS`] in order. [`BASELINE_SQL`] is the first of them.

// Rust guideline compliant 2026-07-21

use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, TransactionTrait};
use sea_orm_migration::prelude::{MigrationName, MigrationTrait, MigratorTrait, SchemaManager};

use crate::{MIGRATION_LOCK_KEY, error::DbError};

/// The baseline schema, as one applyable SQL script.
///
/// It is the first migration in [`MIGRATIONS`]: a fresh install starts here, and
/// every later migration is listed after it.
pub const BASELINE_SQL: &str = include_str!("../migrations/0001_baseline.sql");

/// Every migration, as `(name, SQL)`, in the order [`run_migrations`] applies them.
// Add a later migration by writing `migrations/000N_<name>.sql` and appending
// ("000N_<name>", include_str!("../migrations/000N_<name>.sql")) to this list.
pub const MIGRATIONS: &[(&str, &str)] = &[
    ("0001_baseline", BASELINE_SQL),
    (
        "0002_infra_suspect",
        include_str!("../migrations/0002_infra_suspect.sql"),
    ),
    (
        "0003_flaky_since",
        include_str!("../migrations/0003_flaky_since.sql"),
    ),
    (
        "0004_acknowledge",
        include_str!("../migrations/0004_acknowledge.sql"),
    ),
    (
        "0005_issue_reopen",
        include_str!("../migrations/0005_issue_reopen.sql"),
    ),
    (
        "0006_first_seen",
        include_str!("../migrations/0006_first_seen.sql"),
    ),
    (
        "0007_digest_state",
        include_str!("../migrations/0007_digest_state.sql"),
    ),
    ("0008_auth", include_str!("../migrations/0008_auth.sql")),
    ("0009_login", include_str!("../migrations/0009_login.sql")),
    ("0010_oauth", include_str!("../migrations/0010_oauth.sql")),
    ("0011_oidc", include_str!("../migrations/0011_oidc.sql")),
    (
        "0012_trackers",
        include_str!("../migrations/0012_trackers.sql"),
    ),
    (
        "0013_group_mappings",
        include_str!("../migrations/0013_group_mappings.sql"),
    ),
    (
        "0014_tracker_write_keys",
        include_str!("../migrations/0014_tracker_write_keys.sql"),
    ),
    (
        "0015_upload_forge",
        include_str!("../migrations/0015_upload_forge.sql"),
    ),
    (
        "0016_report_trace_context",
        include_str!("../migrations/0016_report_trace_context.sql"),
    ),
];

/// One [`SqlMigration`] per `(name, SQL)` entry, in the order the list gives.
#[must_use]
pub fn sql_migrations(
    list: &'static [(&'static str, &'static str)],
) -> Vec<Box<dyn MigrationTrait>> {
    list.iter()
        .map(|&(name, sql)| Box::new(SqlMigration { name, sql }) as Box<dyn MigrationTrait>)
        .collect()
}

/// Every table the baseline creates.
const APP_TABLES: [&str; 11] = [
    "job_executions",
    "job_score_history",
    "jobs",
    "pipelines",
    "projects",
    "reports",
    "repos",
    "test_cases",
    "test_executions",
    "test_runs",
    "test_score_history",
];

/// The migration set of a `FlakeRadar` database.
#[derive(Debug)]
pub struct Migrator;

#[sea_orm_migration::async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        sql_migrations(MIGRATIONS)
    }
}

/// One SQL script in the migration set, applied statement by statement.
#[derive(Debug)]
pub struct SqlMigration {
    /// The name recorded in `seaql_migrations`, such as `0001_baseline`.
    pub name: &'static str,
    /// The script, split by [`split_statements`] and run in order.
    pub sql: &'static str,
}

impl MigrationName for SqlMigration {
    fn name(&self) -> &'static str {
        self.name
    }
}

#[sea_orm_migration::async_trait::async_trait]
impl MigrationTrait for SqlMigration {
    #[expect(
        elided_lifetimes_in_paths,
        reason = "the trait method takes `&SchemaManager`; naming its lifetime makes \
                  it early-bound and the signature no longer matches the trait"
    )]
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for statement in split_statements(self.sql) {
            manager
                .get_connection()
                .execute_unprepared(statement)
                .await?;
        }
        Ok(())
    }
}

/// Applies the baseline schema to a fresh database, once.
///
/// The whole run is one transaction behind the advisory lock
/// [`MIGRATION_LOCK_KEY`], so replicas that start together migrate once: the
/// first takes the lock, and the rest find nothing to do. The transaction
/// disables the pool's statement timeout with `SET LOCAL statement_timeout = 0`,
/// so a scan over a large table completes. A database that holds application
/// tables this server did not create is refused before anything is written.
///
/// # Errors
///
/// Returns [`DbError::ForeignDatabase`] when the database holds such tables,
/// [`DbError::NewerDatabase`] when it holds a migration this version does not
/// know, and [`DbError::Database`] when the server rejects the migration.
pub async fn run_migrations(db: &DatabaseConnection) -> Result<(), DbError> {
    let transaction = db.begin().await?;
    transaction
        .execute_unprepared("SET LOCAL statement_timeout = 0")
        .await?;
    let lock = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock($1)",
        [MIGRATION_LOCK_KEY.into()],
    );
    transaction.execute_raw(lock).await?;
    ensure_created_by_us(&transaction).await?;
    if let Some(migration) = first_unknown_migration(&transaction).await? {
        return Err(DbError::NewerDatabase { migration });
    }
    Migrator::up(&transaction, None).await?;
    transaction.commit().await?;
    Ok(())
}

/// Refuses a database whose application tables this server did not create.
///
/// An application table with no `seaql_migrations` table beside it belongs to a
/// schema `FlakeRadar` has no record of, so it changes nothing and stops.
async fn ensure_created_by_us(db: &impl ConnectionTrait) -> Result<(), DbError> {
    if table_exists(db, "seaql_migrations").await? {
        return Ok(());
    }
    if let Some(table) = first_app_table(db).await? {
        return Err(DbError::ForeignDatabase {
            detail: format!("it holds a {table} table but no seaql_migrations table"),
        });
    }
    Ok(())
}

/// The first applied migration this version does not know, in version order.
///
/// `sea-orm-migration` would stop later with its raw missing-file error. Reading
/// the applied versions first names the migration and tells an operator to start
/// a newer FlakeRadar or restore a backup.
async fn first_unknown_migration(db: &impl ConnectionTrait) -> Result<Option<String>, DbErr> {
    if !table_exists(db, "seaql_migrations").await? {
        return Ok(None);
    }
    let statement = Statement::from_string(
        DbBackend::Postgres,
        "SELECT version FROM seaql_migrations ORDER BY version".to_owned(),
    );
    for row in db.query_all_raw(statement).await? {
        let version: String = row.try_get("", "version")?;
        if !MIGRATIONS.iter().any(|(name, _)| *name == version) {
            return Ok(Some(version));
        }
    }
    Ok(None)
}

/// Reports whether `public.<table>` exists, as a table or a view.
async fn table_exists(db: &impl ConnectionTrait, table: &str) -> Result<bool, DbErr> {
    let statement = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = $1) AS present",
        [table.into()],
    );
    let row = db
        .query_one_raw(statement)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("information_schema.tables".to_owned()))?;
    row.try_get("", "present")
}

/// The name of one baseline table in the database, if any exists.
async fn first_app_table(db: &impl ConnectionTrait) -> Result<Option<String>, DbErr> {
    let statement = Statement::from_string(
        DbBackend::Postgres,
        "SELECT table_name FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_type = 'BASE TABLE'"
            .to_owned(),
    );
    Ok(db
        .query_all_raw(statement)
        .await?
        .into_iter()
        .filter_map(|row| row.try_get::<String>("", "table_name").ok())
        .find(|name| APP_TABLES.contains(&name.as_str())))
}

/// Splits an SQL script into statements, one per top-level semicolon.
///
/// Single-quoted literals, double-quoted identifiers and `--` comments are
/// honoured, so a semicolon inside one does not end a statement. A comment stays
/// attached to the statement it precedes, which the server ignores. Dollar-quoted
/// strings are not supported, and the baseline does not use them.
#[must_use]
pub fn split_statements(script: &str) -> Vec<&str> {
    let mut statements = Vec::new();
    let mut start = 0;
    let mut chars = script.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\'' | '"' => skip_quoted(&mut chars, ch),
            '-' if chars.as_str().starts_with('-') => skip_line_comment(&mut chars),
            ';' => {
                push_statement(script, start, index, &mut statements);
                start = index + 1;
            }
            _ => {}
        }
    }
    push_statement(script, start, script.len(), &mut statements);
    statements
}

/// Advances past a quoted run, doubling the quote character to escape it.
fn skip_quoted(chars: &mut std::str::CharIndices<'_>, quote: char) {
    while let Some((_, ch)) = chars.next() {
        if ch == quote {
            if chars.as_str().starts_with(quote) {
                chars.next();
            } else {
                return;
            }
        }
    }
}

/// Advances past the rest of a `--` comment, not including its newline.
fn skip_line_comment(chars: &mut std::str::CharIndices<'_>) {
    for (_, ch) in chars.by_ref() {
        if ch == '\n' {
            return;
        }
    }
}

/// Appends `script[start..end]` unless it holds no SQL.
fn push_statement<'a>(script: &'a str, start: usize, end: usize, out: &mut Vec<&'a str>) {
    // The bounds come from the scan, and an empty slice is skipped like comments.
    let statement = script.get(start..end).unwrap_or_default();
    if !is_only_comments(statement) {
        out.push(statement);
    }
}

/// Whether `sql` is whitespace and `--` comments with no statement in it.
fn is_only_comments(sql: &str) -> bool {
    sql.lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with("--"))
}
