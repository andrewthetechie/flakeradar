//! Database layer for FlakeRadar: the baseline migration, entities, queries,
//! processing and retention.
//!
//! PostgreSQL is the only supported database, reached through SeaORM 2. Errors
//! are canonical structs rather than `anyhow`, because more than one crate
//! depends on this one.
//!
//! [`connect()`] builds the pool the server and the workers share;
//! [`run_migrations`] brings a fresh database up to the baseline schema. The
//! entities in [`entities`] are generated from that schema, so a query never
//! spells a column name by hand.

// Rust guideline compliant 2026-07-21

#![cfg_attr(
    test,
    expect(
        clippy::expect_used,
        reason = "a unit test fails loudly when the rule under test is wrong"
    )
)]

pub mod acknowledge;
mod attribution;
pub mod audit;
pub mod auth;
mod batching;
pub mod clock;
mod connect;
pub mod decision;
mod deletes;
pub mod digest;
mod entity;
mod error;
pub mod federated;
pub mod filing;
pub mod group_mapping;
mod identity;
pub mod issue_links;
pub mod link;
pub mod login;
mod metrics;
mod migration;
pub mod oauth;
pub mod oidc_login;
pub mod processing;
pub mod quarantine;
pub mod reads;
mod report_intake;
pub mod retention;
pub mod score_history;
pub mod sql;
mod tier;
pub mod totp;
pub mod tracker_write_keys;
pub mod trackers;

/// The `SeaORM` entities, generated from the baseline schema by `sea-orm-cli`.
///
/// Regeneration overwrites every file in the module, so a doc comment in one of
/// them would fail the CI check that regenerates them. The two names
/// `CONTEXT.md` spells differently are therefore noted here: `test_cases` holds
/// Tests, and `confirmed_flake_count` is a Proven flake count.
#[expect(
    missing_docs,
    reason = "sea-orm-cli generate entity writes these files; a doc comment here \
              would be erased by the next generation CI checks"
)]
pub mod entities;

// Items from the modules this crate keeps private. Each has exactly this one
// path: the module it is written in is not public, so `flakeradar_db::<item>`
// and `flakeradar_db::<module>::<item>` can never both resolve.
#[doc(inline)]
pub use attribution::{
    SIBLING_MAX, explained_ci_job_ids, summary_explaining_siblings, unexplained_failure_counts,
};
#[doc(inline)]
pub use batching::{CHUNK, chunks, owned_chunks};
#[doc(inline)]
pub use connect::{
    DATABASE_APPLICATION_NAME, DbSettings, connect, connect_session, is_postgres_url,
};
#[doc(inline)]
pub use deletes::{
    DeleteError, DeletedProject, DeletedRepo, FiledIssue, ProjectDelete, delete_project,
    delete_repo,
};
#[doc(inline)]
pub use error::DbError;
#[doc(inline)]
pub use identity::{get_or_create_project, get_or_create_repo};
#[doc(inline)]
pub use metrics::{
    QueueFacts, job_tier_counts, last_processed_at, processor_lock_holder, queue_facts, reachable,
    report_status_counts, test_tier_counts,
};
#[doc(inline)]
pub use migration::{
    BASELINE_SQL, MIGRATIONS, Migrator, SqlMigration, run_migrations, split_statements,
    sql_migrations,
};
#[doc(inline)]
pub use report_intake::{
    DismissAnswer, NewJunitReport, NewPipelineReport, RetryAnswer, StoredReport,
    accept_junit_report, accept_pipeline_report, complete_report, dismiss_failed_report,
    fail_report, find_junit_duplicate, list_reports, report_kind, report_status, report_summary,
    requeue_report, reset_for_retry, retry_failed_report, stored_ci_run_attempt, stored_junit_body,
    stored_pipeline_report, stored_report,
};

/// Advisory-lock key that serializes the startup migration.
///
/// Several server replicas start at once and must not race, so the migration runs
/// under this key. It is fixed rather than chosen per run: a database an older
/// instance could reach is still only migrated once at a time.
pub const MIGRATION_LOCK_KEY: i64 = 726_300_001;

/// Advisory-lock key that elects the single Report processor.
///
/// Exactly one processor runs however many FlakeRadar replicas are started, and
/// the key is fixed so every version of this binary agrees on which one.
pub const WORKER_LOCK_KEY: i64 = 726_300_002;

/// Advisory-lock key that serializes Report processing and retention writes.
///
/// The session lock can die while its processing transaction on the pool still
/// runs. Each `process_next` transaction and each `run_prune` round takes this
/// transaction-scoped key with `pg_try_advisory_xact_lock` before it changes
/// rows, so two scoring writers never commit Report work at the same time.
pub const PROCESSING_LOCK_KEY: i64 = 726_300_005;
