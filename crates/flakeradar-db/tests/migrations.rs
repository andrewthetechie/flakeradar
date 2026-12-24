//! The baseline migration: what it creates, that it runs once, and that it
//! refuses a database whose tables it did not create.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when the fixture it just built is missing"
)]

use flakeradar_db::{
    BASELINE_SQL, DbError, MIGRATIONS, Migrator, get_or_create_project, run_migrations,
    split_statements, sql_migrations,
};
use flakeradar_test_support::{TestDb, make_execution, make_project, make_run, make_test_case};
use sea_orm::{ConnectionTrait, DatabaseBackend, EntityTrait, Statement};
use sea_orm_migration::prelude::{MigrationTrait, MigratorTrait};

/// Parses an RFC 3339 instant, so the backfill inputs read as timestamps.
fn parsed(instant: &str) -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::parse_from_rfc3339(instant).expect("a readable instant")
}

/// Every table the baseline creates, sorted.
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

/// The baseline tables the database holds, sorted.
async fn app_tables(db: &impl ConnectionTrait) -> Vec<String> {
    let statement = Statement::from_string(
        DatabaseBackend::Postgres,
        "SELECT table_name FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY table_name"
            .to_owned(),
    );
    db.query_all_raw(statement)
        .await
        .expect("information_schema is readable")
        .into_iter()
        .filter_map(|row| row.try_get::<String>("", "table_name").ok())
        .filter(|name| APP_TABLES.contains(&name.as_str()))
        .collect()
}

/// Whether the migration bookkeeping table exists.
async fn migration_table_exists(db: &impl ConnectionTrait) -> bool {
    let statement = Statement::from_string(
        DatabaseBackend::Postgres,
        "SELECT to_regclass('public.seaql_migrations') IS NOT NULL AS present".to_owned(),
    );
    db.query_one_raw(statement)
        .await
        .expect("information_schema is readable")
        .and_then(|row| row.try_get::<bool>("", "present").ok())
        .unwrap_or(false)
}

/// The detail of a foreign-database refusal, or a panic naming the other error.
fn the_refusal_message(error: DbError) -> String {
    let DbError::ForeignDatabase { detail } = error else {
        panic!("expected a foreign-database refusal, got {error:?}");
    };
    detail
}

/// The versions `seaql_migrations` holds, sorted by name.
async fn applied_versions(db: &impl ConnectionTrait) -> Vec<String> {
    let statement = Statement::from_string(
        DatabaseBackend::Postgres,
        "SELECT version FROM seaql_migrations ORDER BY version".to_owned(),
    );
    db.query_all_raw(statement)
        .await
        .expect("the migration table is readable")
        .into_iter()
        .map(|row| row.try_get::<String>("", "version").expect("a version"))
        .collect()
}

/// Whether `public.<table>` holds a `column`.
async fn column_exists(db: &impl ConnectionTrait, table: &str, column: &str) -> bool {
    let statement = Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = $1 AND column_name = $2) AS present",
        [table.into(), column.into()],
    );
    db.query_one_raw(statement)
        .await
        .expect("information_schema is readable")
        .and_then(|row| row.try_get::<bool>("", "present").ok())
        .unwrap_or(false)
}

#[tokio::test]
async fn migrations_create_every_table() {
    let db = TestDb::new().await.expect("a migrated test database");
    assert_eq!(app_tables(db.connection()).await, APP_TABLES);
}

#[tokio::test]
async fn a_second_migration_run_migrates_nothing() {
    let db = TestDb::new().await.expect("a migrated test database");
    run_migrations(db.connection())
        .await
        .expect("a second run finds nothing to do");
    assert_eq!(
        applied_versions(db.connection()).await,
        [
            "0001_baseline",
            "0002_infra_suspect",
            "0003_flaky_since",
            "0004_acknowledge",
            "0005_issue_reopen",
            "0006_first_seen",
            "0007_digest_state",
            "0008_auth",
            "0009_login",
            "0010_oauth",
            "0011_oidc",
            "0012_trackers",
            "0013_group_mappings",
            "0014_tracker_write_keys",
            "0015_upload_forge",
            "0016_report_trace_context"
        ]
    );
}

/// The `trace_context` column `0016` adds: nullable text, so an upload with no
/// sampled trace stores NULL.
#[tokio::test]
async fn the_added_trace_context_column_is_nullable_text() {
    let db = TestDb::new().await.expect("a migrated test database");
    assert_eq!(
        column_shape(db.connection(), "reports", "trace_context").await,
        ("text".to_owned(), "YES".to_owned()),
        "reports.trace_context is text and nullable"
    );
}

/// A database at 0014 gets 0015 and then 0016 in one start, in order.
#[tokio::test]
async fn a_database_at_0014_gets_0015_then_0016() {
    let db = TestDb::empty().await.expect("an empty test database");
    Migrator::up(db.connection(), Some(14))
        .await
        .expect("migrations through 0014 apply");
    run_migrations(db.connection())
        .await
        .expect("0015 and 0016 apply in order");
    let versions = applied_versions(db.connection()).await;
    let position = |name: &str| {
        versions
            .iter()
            .position(|version| version == name)
            .unwrap_or_else(|| panic!("{name} is applied"))
    };
    assert!(position("0015_upload_forge") < position("0016_report_trace_context"));
    assert!(column_exists(db.connection(), "repos", "upload_forge_kind").await);
    assert!(column_exists(db.connection(), "reports", "trace_context").await);
}

#[tokio::test]
async fn a_newer_migration_is_named_with_the_backup_path() {
    let db = TestDb::new().await.expect("a migrated test database");
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "INSERT INTO seaql_migrations (version, applied_at) VALUES ($1, 0)",
            ["0017_from_a_newer_flakeradar".into()],
        ))
        .await
        .expect("the newer migration is recorded");
    let error = run_migrations(db.connection())
        .await
        .expect_err("a database with a newer migration is refused");
    let message = error.to_string();
    for expected in ["newer FlakeRadar", "0017_from_a_newer_flakeradar", "backup"] {
        assert!(message.contains(expected), "{expected}: {message}");
    }
}

/// The column `0002_infra_suspect` adds, as the applied schema records it.
#[tokio::test]
async fn the_added_infra_suspect_column_is_not_null_with_a_false_default() {
    let db = TestDb::new().await.expect("a migrated test database");
    let statement = Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT data_type, is_nullable, column_default FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = $1 AND column_name = $2",
        ["test_runs".into(), "infra_suspect".into()],
    );
    let row = db
        .connection()
        .query_one_raw(statement)
        .await
        .expect("information_schema is readable")
        .expect("the migrated schema holds the column");
    assert_eq!(
        (
            row.try_get::<String>("", "data_type").expect("a data type"),
            row.try_get::<String>("", "is_nullable")
                .expect("a nullability"),
            row.try_get::<Option<String>>("", "column_default")
                .expect("a default")
                .as_deref()
        ),
        ("boolean".to_owned(), "NO".to_owned(), Some("false")),
        "test_runs.infra_suspect is boolean, NOT NULL, and defaults to false"
    );
}

/// The data type and nullability `public.<table>.<column>` records, or a panic
/// naming the missing column.
async fn column_shape(db: &impl ConnectionTrait, table: &str, column: &str) -> (String, String) {
    let statement = Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT data_type, is_nullable FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = $1 AND column_name = $2",
        [table.into(), column.into()],
    );
    let row = db
        .query_one_raw(statement)
        .await
        .expect("information_schema is readable")
        .expect("the migrated schema holds the column");
    (
        row.try_get::<String>("", "data_type").expect("a data type"),
        row.try_get::<String>("", "is_nullable")
            .expect("a nullability"),
    )
}

/// The columns `0004_acknowledge` adds, as the applied schema records them: both
/// nullable, with the timestamp and text types the migration asks for.
#[tokio::test]
async fn the_added_acknowledge_columns_are_nullable() {
    let db = TestDb::new().await.expect("a migrated test database");
    for (table, column, data_type) in [
        (
            "test_cases",
            "acknowledged_until",
            "timestamp with time zone",
        ),
        ("test_cases", "acknowledge_reason", "text"),
        ("jobs", "acknowledged_until", "timestamp with time zone"),
        ("jobs", "acknowledge_reason", "text"),
    ] {
        assert_eq!(
            column_shape(db.connection(), table, column).await,
            (data_type.to_owned(), "YES".to_owned()),
            "{table}.{column} is {data_type} and nullable"
        );
    }
}

/// The columns `0005_issue_reopen` adds, as the applied schema records them: both
/// nullable, with the integer and timestamp types the migration asks for.
/// The legacy link columns are gone after 0012 and the new table carries the
/// Issue link states.
#[tokio::test]
async fn the_legacy_issue_columns_are_dropped_and_issue_links_has_its_shape() {
    let db = TestDb::new().await.expect("a migrated test database");
    for table in ["test_cases", "jobs"] {
        for column in [
            "github_issue_number",
            "github_issue_filed",
            "github_issue_checked_at",
            "github_issue_closed",
            "github_issue_fixed_noted_at",
            "github_issue_last_closed_number",
            "github_issue_last_closed_at",
        ] {
            assert!(
                !column_exists(db.connection(), table, column).await,
                "{table}.{column} is dropped"
            );
        }
    }
    assert_eq!(
        column_shape(db.connection(), "issue_links", "state").await,
        ("character varying".to_owned(), "NO".to_owned())
    );
    assert_eq!(
        column_shape(db.connection(), "issue_links", "closed_at").await,
        ("timestamp with time zone".to_owned(), "YES".to_owned())
    );
}

#[tokio::test]
async fn the_added_first_seen_column_is_not_null_and_backfilled() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = get_or_create_project(
        db.connection(),
        "acme/app",
        "backend",
        parsed("2026-09-01T00:00:00+00:00"),
    )
    .await
    .expect("a Project");
    let a = make_test_case(&project).create(&db).await;
    let with_no_executions = make_test_case(&project)
        .name("t2")
        .last_seen_at(parsed("2026-09-10T00:00:00+00:00").fixed_offset())
        .create(&db)
        .await;
    let run = make_run(&project).create(&db).await;
    make_execution(&a, &run)
        .created_at(parsed("2026-09-05T00:00:00+00:00"))
        .create(&db)
        .await;
    make_execution(&a, &run)
        .created_at(parsed("2026-09-01T00:00:00+00:00"))
        .create(&db)
        .await;

    let (_, sql) = MIGRATIONS
        .iter()
        .find(|(name, _)| *name == "0006_first_seen")
        .expect("the first-seen migration is in the set");
    let backfill = split_statements(sql)
        .into_iter()
        .find(|statement| statement.contains("UPDATE test_cases"))
        .expect("the migration holds the backfill");
    db.connection()
        .execute_unprepared(backfill)
        .await
        .expect("the backfill runs");

    let a_row = flakeradar_db::entities::test_cases::Entity::find_by_id(a.id)
        .one(db.connection())
        .await
        .expect("the Tests are readable")
        .expect("the Test exists");
    let b_row = flakeradar_db::entities::test_cases::Entity::find_by_id(with_no_executions.id)
        .one(db.connection())
        .await
        .expect("the Tests are readable")
        .expect("the Test exists");
    assert_eq!(
        a_row.first_seen_at,
        parsed("2026-09-01T00:00:00+00:00"),
        "the backfill takes the earliest Execution"
    );
    assert_eq!(
        b_row.first_seen_at,
        parsed("2026-09-10T00:00:00+00:00"),
        "a Test with no Executions falls back to last_seen_at"
    );
    assert_eq!(
        column_shape(db.connection(), "test_cases", "first_seen_at").await,
        ("timestamp with time zone".to_owned(), "NO".to_owned()),
        "test_cases.first_seen_at is a timestamp and NOT NULL"
    );
}

/// The table `0007_digest_state` creates: one singleton row, whose id the check
/// constraint pins to 1, holding the last digest slot that was sent.
#[tokio::test]
async fn the_digest_state_table_holds_only_id_one() {
    let db = TestDb::new().await.expect("a migrated test database");
    assert_eq!(
        column_shape(db.connection(), "digest_state", "id").await,
        ("smallint".to_owned(), "NO".to_owned()),
        "digest_state.id is a smallint and NOT NULL"
    );
    assert_eq!(
        column_shape(db.connection(), "digest_state", "last_sent_at").await,
        ("timestamp with time zone".to_owned(), "NO".to_owned()),
        "digest_state.last_sent_at is a timestamp and NOT NULL"
    );

    let error = db
        .connection()
        .execute_unprepared("INSERT INTO digest_state VALUES (2, now())")
        .await
        .expect_err("the check constraint refuses an id other than 1");
    assert!(
        error.to_string().contains("check constraint"),
        "the refusal names the check constraint: {error}"
    );

    db.connection()
        .execute_unprepared("INSERT INTO digest_state VALUES (1, now())")
        .await
        .expect("(1, now()) inserts once");
    let row = flakeradar_db::entities::digest_state::Entity::find_by_id(1_i16)
        .one(db.connection())
        .await
        .expect("the table is readable through the entity")
        .expect("the row with id 1 exists");
    assert_eq!(row.id, 1_i16, "the entity reads back the singleton row");

    let error = db
        .connection()
        .execute_unprepared("INSERT INTO digest_state VALUES (1, now())")
        .await
        .expect_err("the primary key refuses a second row");
    assert!(
        error.to_string().contains("duplicate key"),
        "the second insert is refused as a duplicate: {error}"
    );
}

/// A migration set with two entries after the baseline, one depending on the other.
const ORDERED: &[(&str, &str)] = &[
    ("0001_baseline", BASELINE_SQL),
    ("0002_first", "CREATE TABLE follow_on (id integer NOT NULL)"),
    ("0003_second", "ALTER TABLE follow_on ADD COLUMN note text"),
];

/// A migrator with two migrations after the baseline.
#[derive(Debug)]
struct Ordered;

#[sea_orm_migration::async_trait::async_trait]
impl MigratorTrait for Ordered {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        sql_migrations(ORDERED)
    }
}

#[tokio::test]
async fn migrations_after_the_baseline_apply_in_listed_order() {
    let db = TestDb::empty().await.expect("an empty test database");
    for _ in 0..2 {
        Ordered::up(db.connection(), None)
            .await
            .expect("a run applies every listed migration");
    }
    assert_eq!(
        applied_versions(db.connection()).await,
        ["0001_baseline", "0002_first", "0003_second"],
        "each migration is recorded once, in listed order"
    );
    assert!(
        column_exists(db.connection(), "follow_on", "note").await,
        "0003_second ran after 0002_first created its table"
    );
}

#[test]
fn the_migrator_lists_the_baseline_and_the_added_migration_by_name() {
    let migrations = Migrator::migrations();
    assert_eq!(
        migrations.len(),
        16,
        "the shipped set holds the baseline and every migration after it"
    );
    assert_eq!(
        migrations.first().expect("a set with seven entries").name(),
        "0001_baseline",
        "the recorded name is unchanged, so an existing install still matches"
    );
    assert_eq!(
        migrations.get(1).expect("a set with seven entries").name(),
        "0002_infra_suspect",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations.get(2).expect("a set with seven entries").name(),
        "0003_flaky_since",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations.get(3).expect("a set with seven entries").name(),
        "0004_acknowledge",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations.get(4).expect("a set with seven entries").name(),
        "0005_issue_reopen",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations.get(5).expect("a set with seven entries").name(),
        "0006_first_seen",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations.get(6).expect("a set with seven entries").name(),
        "0007_digest_state",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations.get(7).expect("a set with eight entries").name(),
        "0008_auth",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations.get(8).expect("a set with nine entries").name(),
        "0009_login",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations.get(9).expect("a set with twelve entries").name(),
        "0010_oauth",
        "the added migration is recorded under its own name"
    );
    assert_eq!(
        migrations
            .get(10)
            .expect("a set with fourteen entries")
            .name(),
        "0011_oidc",
        "the OIDC migration is recorded under its own name"
    );
    assert_eq!(
        migrations
            .get(11)
            .expect("a set with fourteen entries")
            .name(),
        "0012_trackers",
        "the Trackers migration is recorded under its own name"
    );
    assert_eq!(
        migrations
            .get(12)
            .expect("a set with fourteen entries")
            .name(),
        "0013_group_mappings",
        "the Group mapping migration is recorded under its own name"
    );
    assert_eq!(
        migrations
            .get(13)
            .expect("a set with fifteen entries")
            .name(),
        "0014_tracker_write_keys",
        "the Tracker write keys migration is recorded under its own name"
    );
    for (index, name) in [(14, "0015_upload_forge"), (15, "0016_report_trace_context")] {
        assert_eq!(
            migrations
                .get(index)
                .expect("a set with sixteen entries")
                .name(),
            name,
            "each added migration is recorded under its own name"
        );
    }
}

#[tokio::test]
async fn migration_0015_adds_nullable_upload_forge_columns_with_the_source_forge_rules() {
    let db = TestDb::new().await.expect("a migrated test database");
    assert!(column_exists(db.connection(), "repos", "upload_forge_kind").await);
    assert!(column_exists(db.connection(), "repos", "upload_forge_address").await);
    let project = make_project()
        .repo("acme/upload")
        .project("default")
        .create(&db)
        .await;
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT upload_forge_kind, upload_forge_address FROM repos WHERE id = $1",
            [project.repo_id.into()],
        ))
        .await
        .expect("repos reads")
        .expect("one Repo");
    assert_eq!(
        row.try_get::<Option<String>>("", "upload_forge_kind")
            .expect("kind"),
        None
    );
    assert_eq!(
        row.try_get::<Option<String>>("", "upload_forge_address")
            .expect("address"),
        None
    );
    for statement in [
        "UPDATE repos SET upload_forge_kind = 'gitlab'",
        "UPDATE repos SET upload_forge_address = 'https://gitlab.example'",
        "UPDATE repos SET upload_forge_kind = 'gitlab', upload_forge_address = NULL",
        "UPDATE repos SET upload_forge_kind = NULL, upload_forge_address = 'https://gitlab.example'",
        "UPDATE repos SET upload_forge_kind = 'bitbucket', upload_forge_address = 'https://bitbucket.example'",
    ] {
        let result = db.connection().execute_unprepared(statement).await;
        assert!(result.is_err(), "{statement} must be refused");
    }
    db.connection()
        .execute_unprepared(
            "UPDATE repos SET upload_forge_kind = 'gitlab', \
             upload_forge_address = 'https://gitlab.example'",
        )
        .await
        .expect("a valid pair writes");
    db.connection()
        .execute_unprepared(
            "UPDATE repos SET upload_forge_kind = NULL, upload_forge_address = NULL",
        )
        .await
        .expect("clearing both writes");
}

#[tokio::test]
async fn concurrent_migration_runs_apply_the_baseline_once() {
    let db = TestDb::empty().await.expect("an empty test database");
    let (first, second) = tokio::join!(
        run_migrations(db.connection()),
        run_migrations(db.connection())
    );
    first.expect("the first run migrates");
    second.expect("the second run waits and migrates nothing");
    assert_eq!(app_tables(db.connection()).await, APP_TABLES);
}

#[tokio::test]
async fn app_tables_without_a_migration_table_are_refused() {
    let db = TestDb::foreign().await.expect("a foreign test database");

    let error = run_migrations(db.connection())
        .await
        .expect_err("a database with app tables and no migration table is refused");
    let message = error.to_string();
    assert!(message.contains("not created by FlakeRadar"), "{message}");
    assert!(message.contains("an empty database"), "{message}");
    assert!(
        the_refusal_message(error).contains("repos"),
        "the detail names the table"
    );
    assert_eq!(
        app_tables(db.connection()).await,
        ["repos"],
        "the refused database keeps only the table the test created"
    );
    assert!(
        !migration_table_exists(db.connection()).await,
        "nothing was recorded as migrated"
    );
}

#[tokio::test]
async fn unrelated_tables_do_not_make_a_database_foreign() {
    let db = TestDb::empty().await.expect("an empty test database");
    db.connection()
        .execute_unprepared("CREATE TABLE notes (id integer NOT NULL)")
        .await
        .expect("an unrelated table is created");

    run_migrations(db.connection())
        .await
        .expect("a database with no app table is migrated");
    assert_eq!(app_tables(db.connection()).await, APP_TABLES);
}

/// A fresh database with no legacy links gets no Tracker.
#[tokio::test]
async fn an_empty_database_gets_no_tracker() {
    let db = TestDb::new().await.expect("a migrated test database");
    let count = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT count(*) AS value FROM trackers".to_owned(),
        ))
        .await
        .expect("trackers reads")
        .expect("a count");
    assert_eq!(count.try_get::<i64>("", "value").expect("count"), 0);
}

/// One migrated link row, checked field for field.
struct ExpectedLink<'a> {
    tracker_id: i32,
    destination: &'a str,
    issue_id: &'a str,
    key: &'a str,
    url: &'a str,
    state: &'a str,
    filed: bool,
    checked_at: Option<chrono::DateTime<chrono::Utc>>,
    fixed_noted_at: Option<chrono::DateTime<chrono::Utc>>,
    closed_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The link row of `column` = `id`.
fn find_link<'a>(
    rows: &'a [sea_orm::QueryResult],
    column: &str,
    id: i32,
) -> &'a sea_orm::QueryResult {
    rows.iter()
        .find(|row| {
            row.try_get::<Option<i32>>("", column)
                .expect("the target id reads")
                == Some(id)
        })
        .expect("the link row exists")
}

/// Asserts every column a legacy link copies.
fn assert_link_row(row: &sea_orm::QueryResult, expected: &ExpectedLink<'_>) {
    assert_eq!(
        row.try_get::<i32>("", "tracker_id").expect("tracker_id"),
        expected.tracker_id,
        "tracker_id"
    );
    assert_eq!(
        row.try_get::<String>("", "destination")
            .expect("destination"),
        expected.destination,
        "destination"
    );
    assert_eq!(
        row.try_get::<String>("", "issue_id").expect("issue_id"),
        expected.issue_id,
        "issue_id"
    );
    assert_eq!(
        row.try_get::<String>("", "key").expect("key"),
        expected.key,
        "key"
    );
    assert_eq!(
        row.try_get::<String>("", "url").expect("url"),
        expected.url,
        "url"
    );
    assert_eq!(
        row.try_get::<String>("", "state").expect("state"),
        expected.state,
        "state"
    );
    assert_eq!(
        row.try_get::<bool>("", "filed").expect("filed"),
        expected.filed,
        "filed"
    );
    assert_eq!(
        row.try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "checked_at")
            .expect("checked_at"),
        expected.checked_at,
        "checked_at"
    );
    assert_eq!(
        row.try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "fixed_noted_at")
            .expect("fixed_noted_at"),
        expected.fixed_noted_at,
        "fixed_noted_at"
    );
    assert_eq!(
        row.try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "closed_at")
            .expect("closed_at"),
        expected.closed_at,
        "closed_at"
    );
}

/// Every legacy link and remembered close on Tests and Jobs moves to a default
/// GitHub Tracker, declined stays declined, and Repos get their forge.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one migration test checks the Tracker, Repo forge, links and closes for Tests and Jobs"
)]
async fn legacy_links_closes_and_declined_rows_move_to_a_default_github_tracker() {
    let db = TestDb::empty().await.expect("an empty test database");
    Migrator::up(db.connection(), Some(10))
        .await
        .expect("migrations through 0010 apply");
    let checked = "2026-11-01T10:00:00+00:00";
    let noted = "2026-11-02T10:00:00+00:00";
    let closed = "2026-11-03T10:00:00+00:00";
    db.connection()
        .execute_unprepared(
            "INSERT INTO repos (id, name, created_at) VALUES (1, 'acme/app', now());\
             INSERT INTO projects (id, repo_id, name, root, created_at) \
               VALUES (1, 1, 'backend', '', now());\
             INSERT INTO pipelines (id, repo_id, provider, name, created_at) \
               VALUES (1, 1, 'github', 'ci', now());\
             INSERT INTO test_cases (id, project_id, fingerprint, name, last_seen_at, \
               first_seen_at, github_issue_number, github_issue_filed, \
               github_issue_checked_at, github_issue_closed, github_issue_fixed_noted_at, \
               github_issue_last_closed_number, github_issue_last_closed_at) VALUES \
               (1, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'open', now(), now(), 11, true, '2026-11-01T10:00:00+00:00', false, '2026-11-02T10:00:00+00:00', NULL, NULL), \
               (2, 1, 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'declined', now(), now(), 12, false, NULL, true, NULL, NULL, NULL), \
               (3, 1, 'cccccccccccccccccccccccccccccccccccccccc', 'closed', now(), now(), NULL, NULL, NULL, false, NULL, 13, '2026-11-03T10:00:00+00:00'), \
               (4, 1, 'dddddddddddddddddddddddddddddddddddddddd', 'null-filed', now(), now(), 14, NULL, NULL, false, NULL, NULL, NULL), \
               (5, 1, 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee', 'both', now(), now(), 15, true, NULL, false, NULL, 9, '2026-11-03T10:00:00+00:00');\
             INSERT INTO jobs (id, pipeline_id, name, last_seen_at, created_at, \
               github_issue_number, github_issue_filed, github_issue_checked_at, \
               github_issue_closed, github_issue_fixed_noted_at, \
               github_issue_last_closed_number, github_issue_last_closed_at) VALUES \
               (1, 1, 'open-job', now(), now(), 21, true, '2026-11-01T10:00:00+00:00', false, '2026-11-02T10:00:00+00:00', NULL, NULL), \
               (2, 1, 'declined-job', now(), now(), 22, false, NULL, true, NULL, NULL, NULL), \
               (3, 1, 'closed-job', now(), now(), NULL, NULL, NULL, false, NULL, 23, '2026-11-03T10:00:00+00:00');",
        )
        .await
        .expect("legacy rows insert");
    run_migrations(db.connection())
        .await
        .expect("0011, 0012 and 0013 apply to the legacy database");

    let tracker = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT id, name, kind, address, issue_label, declined_label, enabled, is_default, \
                    credential_key_id FROM trackers"
                .to_owned(),
        ))
        .await
        .expect("trackers reads")
        .expect("one Tracker");
    assert_eq!(
        tracker.try_get::<String>("", "name").expect("name"),
        "GitHub"
    );
    assert_eq!(
        tracker.try_get::<String>("", "kind").expect("kind"),
        "github"
    );
    assert_eq!(
        tracker.try_get::<String>("", "address").expect("address"),
        "https://github.com"
    );
    assert!(tracker.try_get::<bool>("", "is_default").expect("default"));
    assert_eq!(
        tracker
            .try_get::<Option<String>>("", "credential_key_id")
            .expect("credential"),
        None
    );
    let tracker_id: i32 = tracker.try_get("", "id").expect("id");
    assert!(tracker_id > 0);
    let instant = |text: &str| parsed(text).with_timezone(&chrono::Utc);
    let forge = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT forge_kind, forge_address FROM repos WHERE id = 1".to_owned(),
        ))
        .await
        .expect("repos reads")
        .expect("one Repo");
    assert_eq!(
        forge.try_get::<String>("", "forge_kind").expect("kind"),
        "github"
    );
    assert_eq!(
        forge.try_get::<String>("", "forge_address").expect("forge"),
        "github.com"
    );

    let rows = db
        .connection()
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT test_case_id, job_id, tracker_id, destination, issue_id, key, url, state, \
                    filed, closed_at, checked_at, fixed_noted_at FROM issue_links \
              ORDER BY destination, test_case_id NULLS LAST, job_id"
                .to_owned(),
        ))
        .await
        .expect("links read");
    assert_eq!(rows.len(), 8);
    let open_test = find_link(&rows, "test_case_id", 1);
    assert_link_row(
        open_test,
        &ExpectedLink {
            tracker_id,
            destination: "acme/app",
            issue_id: "11",
            key: "11",
            url: "https://github.com/acme/app/issues/11",
            state: "open",
            filed: true,
            checked_at: Some(instant(checked)),
            fixed_noted_at: Some(instant(noted)),
            closed_at: None,
        },
    );
    let declined_test = find_link(&rows, "test_case_id", 2);
    assert_link_row(
        declined_test,
        &ExpectedLink {
            tracker_id,
            destination: "acme/app",
            issue_id: "12",
            key: "12",
            url: "https://github.com/acme/app/issues/12",
            state: "declined",
            filed: false,
            checked_at: None,
            fixed_noted_at: None,
            closed_at: None,
        },
    );
    let closed_test = find_link(&rows, "test_case_id", 3);
    assert_link_row(
        closed_test,
        &ExpectedLink {
            tracker_id,
            destination: "acme/app",
            issue_id: "13",
            key: "13",
            url: "https://github.com/acme/app/issues/13",
            state: "closed",
            filed: false,
            checked_at: None,
            fixed_noted_at: None,
            closed_at: Some(instant(closed)),
        },
    );
    let null_filed_test = find_link(&rows, "test_case_id", 4);
    assert_link_row(
        null_filed_test,
        &ExpectedLink {
            tracker_id,
            destination: "acme/app",
            issue_id: "14",
            key: "14",
            url: "https://github.com/acme/app/issues/14",
            state: "open",
            filed: false,
            checked_at: None,
            fixed_noted_at: None,
            closed_at: None,
        },
    );
    let both_test = find_link(&rows, "test_case_id", 5);
    assert_link_row(
        both_test,
        &ExpectedLink {
            tracker_id,
            destination: "acme/app",
            issue_id: "15",
            key: "15",
            url: "https://github.com/acme/app/issues/15",
            state: "open",
            filed: true,
            checked_at: None,
            fixed_noted_at: None,
            closed_at: None,
        },
    );
    assert_eq!(
        rows.iter()
            .filter(|row| {
                row.try_get::<Option<i32>>("", "test_case_id").expect("id") == Some(5)
            })
            .count(),
        1,
        "a live link drops its remembered close"
    );
    let open_job = find_link(&rows, "job_id", 1);
    assert_link_row(
        open_job,
        &ExpectedLink {
            tracker_id,
            destination: "acme/app",
            issue_id: "21",
            key: "21",
            url: "https://github.com/acme/app/issues/21",
            state: "open",
            filed: true,
            checked_at: Some(instant(checked)),
            fixed_noted_at: Some(instant(noted)),
            closed_at: None,
        },
    );
    let declined_job = find_link(&rows, "job_id", 2);
    assert_link_row(
        declined_job,
        &ExpectedLink {
            tracker_id,
            destination: "acme/app",
            issue_id: "22",
            key: "22",
            url: "https://github.com/acme/app/issues/22",
            state: "declined",
            filed: false,
            checked_at: None,
            fixed_noted_at: None,
            closed_at: None,
        },
    );
    let closed_job = find_link(&rows, "job_id", 3);
    assert_link_row(
        closed_job,
        &ExpectedLink {
            tracker_id,
            destination: "acme/app",
            issue_id: "23",
            key: "23",
            url: "https://github.com/acme/app/issues/23",
            state: "closed",
            filed: false,
            checked_at: None,
            fixed_noted_at: None,
            closed_at: Some(instant(closed)),
        },
    );
}

#[tokio::test]
async fn migrations_run_without_the_pool_statement_timeout() {
    let db = TestDb::empty().await.expect("an empty test database");
    Migrator::up(db.connection(), Some(10))
        .await
        .expect("migrations through 0010 apply");
    db.connection()
        .execute_unprepared(
            "INSERT INTO repos (id, name, created_at) VALUES (1, 'acme/app', now());\
             CREATE TABLE observed_timeout (value text NOT NULL);\
             CREATE FUNCTION note_timeout() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
               INSERT INTO observed_timeout (value) \
                 VALUES (current_setting('statement_timeout')); \
               RETURN NEW; END; $$;\
             CREATE TRIGGER note_timeout BEFORE UPDATE ON repos \
               FOR EACH ROW EXECUTE FUNCTION note_timeout();",
        )
        .await
        .expect("the legacy Repo and the timeout trigger are created");
    run_migrations(db.connection())
        .await
        .expect("0011, 0012 and 0013 apply to the legacy database");
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT value FROM observed_timeout LIMIT 1".to_owned(),
        ))
        .await
        .expect("the observed timeout reads")
        .expect("the Repo update fired the trigger");
    assert_eq!(
        row.try_get::<String>("", "value").expect("a timeout"),
        "0",
        "the migration transaction disables the pool's statement timeout"
    );
}

/// A 0.5.0 database at 0010 with rows runs 0011, 0012 and 0013 in one start.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test checks that the three migrations keep the 0.5 rows and add their own schema"
)]
async fn a_0_5_database_runs_0011_0012_and_0013_in_one_start() {
    let db = TestDb::empty().await.expect("an empty test database");
    Migrator::up(db.connection(), Some(10))
        .await
        .expect("migrations through 0010 apply");
    db.connection()
        .execute_unprepared(
            "INSERT INTO users (id, username, username_key, password_hash, access_level, \
               all_repos, created_at) VALUES \
               (1, 'ada', 'ada', 'argon2-hash', 'admin', true, now());\
             INSERT INTO repos (id, name, created_at) VALUES (1, 'acme/app', now());\
             INSERT INTO projects (id, repo_id, name, root, created_at) \
               VALUES (1, 1, 'backend', '', now());\
             INSERT INTO test_cases (id, project_id, fingerprint, name, last_seen_at, \
               first_seen_at, github_issue_number, github_issue_filed, github_issue_closed) \
               VALUES (1, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 't', now(), now(), \
               11, true, false);",
        )
        .await
        .expect("0.5 rows insert");

    run_migrations(db.connection())
        .await
        .expect("0011, 0012 and 0013 apply in one start");

    let versions = applied_versions(db.connection()).await;
    assert_eq!(versions.len(), 16, "{versions:?}");
    assert!(versions.iter().any(|version| version == "0011_oidc"));
    assert!(versions.iter().any(|version| version == "0012_trackers"));
    assert!(
        versions
            .iter()
            .any(|version| version == "0013_group_mappings")
    );
    assert!(
        versions
            .iter()
            .any(|version| version == "0014_tracker_write_keys")
    );
    assert!(
        versions
            .iter()
            .any(|version| version == "0015_upload_forge")
    );
    assert!(
        versions
            .iter()
            .any(|version| version == "0016_report_trace_context")
    );
    assert!(
        column_exists(db.connection(), "users", "last_provider_login_at").await,
        "0011 applied"
    );
    assert!(
        column_exists(db.connection(), "user_identities", "groups").await,
        "0011 applied"
    );
    assert!(
        !column_exists(db.connection(), "test_cases", "github_issue_number").await,
        "0012 dropped the legacy column"
    );
    assert!(
        column_exists(db.connection(), "group_mappings", "group_name").await,
        "0013 applied"
    );
    assert!(
        column_exists(db.connection(), "group_mapping_repos", "repo_name").await,
        "0013 applied"
    );
    assert!(
        column_exists(db.connection(), "tracker_write_keys", "idempotency_key").await,
        "0014 applied"
    );

    let user = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT username, password_hash, last_provider_login_at FROM users WHERE id = 1"
                .to_owned(),
        ))
        .await
        .expect("the User reads")
        .expect("the User survives");
    assert_eq!(user.try_get::<String>("", "username").expect("name"), "ada");
    assert_eq!(
        user.try_get::<Option<String>>("", "password_hash")
            .expect("password"),
        Some("argon2-hash".to_owned())
    );
    assert_eq!(
        user.try_get::<Option<chrono::DateTime<chrono::Utc>>>("", "last_provider_login_at")
            .expect("last provider login"),
        None
    );

    let tracker = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT id, name, is_default FROM trackers".to_owned(),
        ))
        .await
        .expect("trackers read")
        .expect("one default Tracker");
    assert_eq!(
        tracker.try_get::<String>("", "name").expect("name"),
        "GitHub"
    );
    assert!(tracker.try_get::<bool>("", "is_default").expect("default"));
    let tracker_id: i32 = tracker.try_get("", "id").expect("id");
    let link = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT test_case_id, tracker_id, destination, issue_id, state, filed \
               FROM issue_links WHERE test_case_id = 1"
                .to_owned(),
        ))
        .await
        .expect("the Issue link reads")
        .expect("the legacy link migrated");
    assert_eq!(link.try_get::<i32>("", "test_case_id").expect("test"), 1);
    assert_eq!(
        link.try_get::<i32>("", "tracker_id").expect("tracker"),
        tracker_id
    );
    assert_eq!(
        link.try_get::<String>("", "destination")
            .expect("destination"),
        "acme/app"
    );
    assert_eq!(link.try_get::<String>("", "issue_id").expect("issue"), "11");
    assert_eq!(link.try_get::<String>("", "state").expect("state"), "open");
    assert!(link.try_get::<bool>("", "filed").expect("filed"));
}

/// A migrator without `0012_trackers` and its dependent `0014_tracker_write_keys`.
///
/// This is the set an install of the previous main had: 0011 and 0013 applied,
/// 0012 and 0014 missing.
#[derive(Debug)]
struct WithoutTrackers;

#[sea_orm_migration::async_trait::async_trait]
impl MigratorTrait for WithoutTrackers {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        Migrator::migrations()
            .into_iter()
            .filter(|migration| {
                !matches!(
                    migration.name(),
                    "0012_trackers" | "0014_tracker_write_keys"
                )
            })
            .collect()
    }
}

/// A database with 0011 and 0013 gets 0012 on the next start by `run_migrations`.
#[tokio::test]
async fn a_database_with_0011_and_0013_gets_0012_on_the_next_start() {
    let db = TestDb::empty().await.expect("an empty test database");
    WithoutTrackers::up(db.connection(), None)
        .await
        .expect("every migration except 0012 applies");
    let before = applied_versions(db.connection()).await;
    assert_eq!(before.len(), 14, "{before:?}");
    assert!(before.iter().any(|version| version == "0011_oidc"));
    assert!(
        before
            .iter()
            .any(|version| version == "0013_group_mappings")
    );
    assert!(!before.iter().any(|version| version == "0012_trackers"));
    assert!(
        !column_exists(db.connection(), "repos", "forge_kind").await,
        "0012 has not run yet"
    );

    run_migrations(db.connection())
        .await
        .expect("the runner applies the missing 0012 and 0014 after 0013");
    let after = applied_versions(db.connection()).await;
    assert_eq!(after.len(), 16, "{after:?}");
    assert!(after.iter().any(|version| version == "0012_trackers"));
    assert!(
        after
            .iter()
            .any(|version| version == "0014_tracker_write_keys")
    );
    assert!(
        column_exists(db.connection(), "repos", "forge_kind").await,
        "0012 applied"
    );
    assert!(
        column_exists(db.connection(), "repos", "upload_forge_kind").await,
        "0015 applied"
    );
    assert!(
        column_exists(db.connection(), "reports", "trace_context").await,
        "0016 applied"
    );
    assert!(
        column_exists(db.connection(), "trackers", "name").await,
        "0012 applied"
    );
    assert!(
        column_exists(db.connection(), "group_mappings", "group_name").await,
        "0013 stayed applied"
    );
    assert!(
        column_exists(db.connection(), "tracker_write_keys", "idempotency_key").await,
        "0014 applied"
    );
}

/// A failure half way through 0012 rolls back 0011, 0012 and 0013.
#[tokio::test]
async fn a_failed_migration_leaves_the_legacy_schema_and_rows_untouched() {
    let db = TestDb::empty().await.expect("an empty test database");
    Migrator::up(db.connection(), Some(10))
        .await
        .expect("migrations through 0010 apply");
    db.connection()
        .execute_unprepared(
            "INSERT INTO repos (id, name, created_at) VALUES (1, 'acme/old', now());\
             INSERT INTO projects (id, repo_id, name, root, created_at) \
               VALUES (1, 1, 'default', '', now());\
             INSERT INTO test_cases (id, project_id, fingerprint, name, last_seen_at, \
               first_seen_at, github_issue_number) VALUES \
               (1, 1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 't', now(), now(), 9);\
             CREATE FUNCTION refuse_repo_update() RETURNS trigger LANGUAGE plpgsql AS \
               'BEGIN RAISE EXCEPTION ''the repo update failed''; END';\
             CREATE TRIGGER refuse_repo_update BEFORE UPDATE ON repos \
               FOR EACH ROW EXECUTE FUNCTION refuse_repo_update();",
        )
        .await
        .expect("legacy rows and the failing trigger are created");
    let error = run_migrations(db.connection())
        .await
        .expect_err("the interrupted migration fails");
    assert!(error.to_string().contains("repo update failed"), "{error}");
    assert!(
        column_exists(db.connection(), "test_cases", "github_issue_number").await,
        "the legacy column is still there"
    );
    assert!(
        !column_exists(db.connection(), "repos", "forge_kind").await,
        "the earlier Repo column addition rolled back"
    );
    let trackers_table = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT to_regclass('public.trackers') IS NOT NULL AS present".to_owned(),
        ))
        .await
        .expect("schema readable")
        .expect("one row");
    assert!(
        !trackers_table
            .try_get::<bool>("", "present")
            .expect("presence"),
        "the Tracker table creation rolled back"
    );
    let versions = applied_versions(db.connection()).await;
    assert!(!versions.iter().any(|version| version == "0011_oidc"));
    assert!(!versions.iter().any(|version| version == "0012_trackers"));
    assert!(
        !versions
            .iter()
            .any(|version| version == "0013_group_mappings")
    );
    assert!(
        !column_exists(db.connection(), "users", "last_provider_login_at").await,
        "the 0011 User column rolled back with 0012's failure"
    );
    assert!(
        !column_exists(db.connection(), "group_mappings", "group_name").await,
        "the 0013 tables rolled back with 0012's failure"
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT github_issue_number FROM test_cases WHERE id = 1".to_owned(),
        ))
        .await
        .expect("legacy row reads")
        .expect("the Test exists");
    assert_eq!(
        row.try_get::<Option<i32>>("", "github_issue_number")
            .expect("number"),
        Some(9)
    );
}

// Statement splitting is not reachable through a database test alone, so its
// quoting and comment rules are checked beside the runs that apply the script.

#[test]
fn splits_on_top_level_semicolons() {
    assert_eq!(
        split_statements("SELECT 1; SELECT 2;\n"),
        ["SELECT 1", " SELECT 2"]
    );
}

#[test]
fn keeps_semicolons_inside_literals_and_identifiers() {
    let script =
        "CREATE TABLE public.t (\n    v text DEFAULT 'a;b' NOT NULL,\n    \"c;d\" integer\n);\n";
    assert_eq!(split_statements(script).len(), 1);
}

#[test]
fn keeps_a_doubled_quote_inside_a_literal_or_an_identifier() {
    assert_eq!(
        split_statements("INSERT INTO t VALUES ('it''s; fine'); -- x; y\nSELECT 1;").len(),
        2
    );
    assert_eq!(split_statements("SELECT 1 AS \"a\"\"b;c\";").len(), 1);
}

#[test]
fn ignores_semicolons_in_line_comments() {
    assert_eq!(
        split_statements("-- a; comment\nSELECT 1;\n-- trailing\n"),
        ["-- a; comment\nSELECT 1"]
    );
}

#[test]
fn a_dash_that_does_not_open_a_comment_is_sql() {
    // Only `--` starts a comment, so arithmetic keeps its own dash.
    assert_eq!(split_statements("SELECT 1 - 2;"), ["SELECT 1 - 2"]);
}

#[test]
fn an_unterminated_quote_keeps_the_rest_of_the_script() {
    // The quote never closes before the script ends, so the semicolons after it
    // stay inside the one statement the script holds.
    assert_eq!(
        split_statements("SELECT 'open; SELECT 2;"),
        ["SELECT 'open; SELECT 2;"]
    );
}

#[test]
fn skips_blank_statements() {
    assert_eq!(split_statements(";\n ;\n"), Vec::<&str>::new());
}
