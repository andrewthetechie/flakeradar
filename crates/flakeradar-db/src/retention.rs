//! Retention: delete old Reports, Executions and Score history in bounded batches.
//!
//! Each round deletes at most `batch` rows per table, oldest id first, and is its
//! own committed transaction, so a large backlog drains a few thousand rows per
//! interval instead of issuing one delete that the statement timeout would
//! cancel. A run repeats until a round deletes less than a full batch from every
//! table, or until its time budget is spent; running out of budget is a normal
//! return, and the next interval resumes where the committed batches left off.
//!
//! Every round rescores the Tests and Jobs whose Executions it deleted, in the
//! same transaction, so a Test or Job that stopped running decays to a score of
//! 0 and leaves the leaderboard instead of keeping its last cached score
//! forever. Losing old Executions is not news, so the Tier changes that rescore
//! produces are dropped and only their count is logged (ADR 0009).

// Rust guideline compliant 2026-07-21

use chrono::{NaiveDate, TimeDelta};
use flakeradar_core::{defaults, model::EntityKind, model::ReportStatus};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::sea_query::{Expr, ExprTrait as _, Order, Query};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    Statement, TransactionTrait, Value,
};
use tracing::info;

use crate::audit;
use crate::clock::MonotonicClock;
use crate::decision::{self, DecisionKind};
use crate::entities::{reports, test_executions, test_runs};
use crate::error::DbError;
use crate::oauth;
use crate::processing::{ProcessingSettings, rescore};
use crate::sql::{bigint_array, get, required_one, rows};

/// The largest retention window a setting may ask for, in days.
///
/// The cutoff is `now - days`; `chrono` cannot represent an instant more than
/// about 262 000 years from the epoch, so a larger setting is clamped rather than
/// panicking. A window this wide keeps every row, which is what a setting that
/// large meant anyway.
const MAX_RETENTION_DAYS: i64 = 100_000;

/// The settings one retention run reads.
///
/// The binary's `Settings` builds one of these; the database layer cannot depend
/// on the binary's config module, and a test states only the values it changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetentionSettings {
    /// How many days a processed Report is kept.
    pub report_days: i64,
    /// How many days a failed Report is kept; `0` keeps them until a human acts.
    pub failed_report_days: i64,
    /// How many days an Execution, and a Run left empty, is kept.
    pub execution_days: i64,
    /// How many days a Score history row is kept.
    pub history_days: i64,
    /// How many days Audit entries and daily read counts are kept.
    pub audit_days: i64,
    /// How many rows one round deletes per table.
    pub batch: i64,
    /// How long one run may keep pruning before the next interval takes over.
    pub time_budget_seconds: f64,
}

impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            report_days: defaults::REPORT_RETENTION_DAYS,
            failed_report_days: defaults::FAILED_REPORT_RETENTION_DAYS,
            execution_days: defaults::EXECUTION_RETENTION_DAYS,
            history_days: defaults::SCORE_HISTORY_RETENTION_DAYS,
            audit_days: defaults::AUDIT_RETENTION_DAYS,
            batch: defaults::PRUNE_BATCH,
            time_budget_seconds: defaults::PRUNE_TIME_BUDGET_SECONDS,
        }
    }
}

/// What one retention round, or one whole run, deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneResult {
    /// Processed Reports deleted.
    pub reports: u64,
    /// Failed Reports deleted by the optional `failed_report_days` setting.
    pub failed_reports: u64,
    /// Executions deleted.
    pub executions: u64,
    /// Runs deleted once their last Execution was gone.
    pub runs: u64,
    /// Job executions deleted.
    pub job_executions: u64,
    /// Test Score history rows deleted.
    pub test_score_history: u64,
    /// Job Score history rows deleted.
    pub job_score_history: u64,
    /// Quarantines whose human-set expiry had passed, cleared in this round.
    pub expired_quarantines: u64,
    /// Acknowledgements whose human-set end had passed, cleared in this round.
    pub expired_acknowledgements: u64,
    /// Tier changes the rescore of a deleted Execution's Test or Job dropped.
    ///
    /// A prune is not news, so these Notifications are never sent (ADR 0009);
    /// the count is the only record that a change was dropped at all.
    pub notifications_dropped: u64,
    /// Audit log entries deleted.
    pub audit_events: u64,
    /// Daily read-count rows deleted.
    pub audit_read_counts: u64,
    /// Expired MCP authorization requests deleted.
    pub oauth_requests: u64,
    /// Expired MCP access and refresh tokens deleted.
    pub oauth_tokens: u64,
    /// MCP grants with nothing left to use deleted.
    pub oauth_grants: u64,
    /// MCP client registrations deleted.
    pub oauth_clients: u64,
}

impl PruneResult {
    /// Score history rows deleted, from both history tables.
    #[must_use]
    pub fn score_history(&self) -> u64 {
        self.test_score_history + self.job_score_history
    }

    /// Adds one round's counts to a run's totals.
    fn accumulate(&mut self, round: &Self) {
        self.reports += round.reports;
        self.failed_reports += round.failed_reports;
        self.executions += round.executions;
        self.runs += round.runs;
        self.job_executions += round.job_executions;
        self.test_score_history += round.test_score_history;
        self.job_score_history += round.job_score_history;
        self.expired_quarantines += round.expired_quarantines;
        self.expired_acknowledgements += round.expired_acknowledgements;
        self.notifications_dropped += round.notifications_dropped;
        self.audit_events += round.audit_events;
        self.audit_read_counts += round.audit_read_counts;
        self.oauth_requests += round.oauth_requests;
        self.oauth_tokens += round.oauth_tokens;
        self.oauth_grants += round.oauth_grants;
        self.oauth_clients += round.oauth_clients;
    }

    /// Whether one of this round's tables deleted a full batch, so more may remain.
    ///
    /// The two Score history tables are checked separately: a full batch in each
    /// sums to twice the batch size, which a check on the sum would miss.
    fn is_full(&self, batch: u64) -> bool {
        [
            self.reports,
            self.failed_reports,
            self.executions,
            self.runs,
            self.job_executions,
            self.test_score_history,
            self.job_score_history,
            self.audit_events,
            self.oauth_requests,
            self.oauth_tokens,
            self.oauth_grants,
            self.oauth_clients,
        ]
        .into_iter()
        .any(|count| count == batch)
    }
}

/// The instant `days` before `now`.
pub(crate) fn cutoff(now: DateTimeWithTimeZone, days: i64) -> DateTimeWithTimeZone {
    now - TimeDelta::days(days.clamp(-MAX_RETENTION_DAYS, MAX_RETENTION_DAYS))
}

/// A row limit as a count PostgreSQL accepts: a negative setting deletes nothing
/// per round rather than failing the query.
fn batch_limit(batch: i64) -> u64 {
    u64::try_from(batch).unwrap_or_default()
}

/// Deletes one round of expired rows: at most `retention.batch` per table.
///
/// The caller owns the transaction, so the deletes and the rescore they cause
/// commit together. A count equal to the batch size means that table may have
/// more expired rows, so another round is worth running.
///
/// Failed Reports are kept forever unless `failed_report_days` is positive;
/// their age starts when they failed, or when they were ingested if they never
/// got that far.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails; the caller's
/// transaction is then rolled back and nothing in this round is kept.
#[tracing::instrument(target = "flakeradar_otel", name = "prune", skip_all, fields(db.operation.name = "prune"))]
pub async fn prune(
    db: &impl ConnectionTrait,
    now: DateTimeWithTimeZone,
    retention: &RetentionSettings,
    processing: &ProcessingSettings,
) -> Result<PruneResult, DbError> {
    let batch = batch_limit(retention.batch);
    let reports = delete_processed_reports(db, cutoff(now, retention.report_days), batch).await?;
    // Zero and negative values never prune a failed Report, so a misconfigured
    // zero cannot empty the queue of the failures an operator needs to read.
    let failed_reports = if retention.failed_report_days > 0 {
        delete_failed_reports(db, cutoff(now, retention.failed_report_days), batch).await?
    } else {
        0
    };

    let execution_cutoff = cutoff(now, retention.execution_days);
    // The ids of this batch are read before the delete, so the Tests and Jobs
    // that lose Executions can still be rescored afterwards.
    let (executions, stale_tests) =
        expire_executions(db, &TEST_EXECUTIONS, execution_cutoff, batch).await?;
    let (job_executions, stale_jobs) =
        expire_executions(db, &JOB_EXECUTIONS, execution_cutoff, batch).await?;
    // Runs only become deletable once their last Execution is gone.
    let runs = delete_empty_runs(db, execution_cutoff, batch).await?;
    let test_score_history = delete_history(
        db,
        &TEST_HISTORY,
        cutoff(now, retention.history_days).date_naive(),
        batch,
    )
    .await?;
    let job_score_history = delete_history(
        db,
        &JOB_HISTORY,
        cutoff(now, retention.history_days).date_naive(),
        batch,
    )
    .await?;

    let notifications_dropped =
        drop_silent_tier_changes(db, &stale_tests, &stale_jobs, processing).await?;
    // Both decisions lapse through the one path and answer the one named row, so
    // one loop logs and counts either: only the event and the counter it fills
    // belong to a decision.
    let mut expired_quarantines = 0;
    let mut expired_acknowledgements = 0;
    for (which, cleared) in [
        (
            DecisionKind::Quarantine,
            decision::clear_expired(db, DecisionKind::Quarantine, now).await?,
        ),
        (
            DecisionKind::Acknowledge,
            decision::clear_expired(db, DecisionKind::Acknowledge, now).await?,
        ),
    ] {
        for row in &cleared {
            match which {
                DecisionKind::Quarantine => info!(
                    name: "retention.quarantine_expired",
                    kind = row.entity.as_str(),
                    id = row.id,
                    name = %row.name,
                    "Quarantine expired; cleared"
                ),
                DecisionKind::Acknowledge => info!(
                    name: "retention.acknowledgement_expired",
                    kind = row.entity.as_str(),
                    id = row.id,
                    name = %row.name,
                    "Acknowledgement expired; cleared"
                ),
            }
        }
        let cleared = u64::try_from(cleared.len()).unwrap_or(u64::MAX);
        match which {
            DecisionKind::Quarantine => expired_quarantines = cleared,
            DecisionKind::Acknowledge => expired_acknowledgements = cleared,
        }
    }

    let audit = audit::prune(db, cutoff(now, retention.audit_days), batch).await?;
    let oauth = oauth::prune(db, now, batch).await?;

    Ok(PruneResult {
        reports,
        failed_reports,
        executions,
        runs,
        job_executions,
        test_score_history,
        job_score_history,
        expired_quarantines,
        expired_acknowledgements,
        notifications_dropped,
        audit_events: audit.events,
        audit_read_counts: audit.read_counts,
        oauth_requests: oauth.requests,
        oauth_tokens: oauth.tokens,
        oauth_grants: oauth.grants,
        oauth_clients: oauth.clients,
    })
}

/// Deletes one batch of processed Reports older than `cutoff`.
#[tracing::instrument(target = "flakeradar_otel", name = "delete processed reports", skip_all, fields(db.operation.name = "delete processed reports"))]
async fn delete_processed_reports(
    db: &impl ConnectionTrait,
    cutoff: DateTimeWithTimeZone,
    batch: u64,
) -> Result<u64, DbError> {
    Ok(reports::Entity::delete_many()
        .filter(
            reports::Column::Id.in_subquery(
                Query::select()
                    .column(reports::Column::Id)
                    .from(reports::Entity)
                    .and_where(reports::Column::Status.eq(ReportStatus::Processed.as_str()))
                    .and_where(reports::Column::ProcessedAt.lt(cutoff))
                    .order_by(reports::Column::Id, Order::Asc)
                    .limit(batch)
                    .to_owned(),
            ),
        )
        .exec(db)
        .await?
        .rows_affected)
}

/// Deletes one batch of failed Reports older than `cutoff`.
///
/// A failed Report carries the moment it failed; the fallback covers a row that
/// failed before it was processed.
#[tracing::instrument(target = "flakeradar_otel", name = "delete failed reports", skip_all, fields(db.operation.name = "delete failed reports"))]
async fn delete_failed_reports(
    db: &impl ConnectionTrait,
    cutoff: DateTimeWithTimeZone,
    batch: u64,
) -> Result<u64, DbError> {
    Ok(reports::Entity::delete_many()
        .filter(
            reports::Column::Id.in_subquery(
                Query::select()
                    .column(reports::Column::Id)
                    .from(reports::Entity)
                    .and_where(reports::Column::Status.eq(ReportStatus::Failed.as_str()))
                    .and_where(Expr::cust_with_values(
                        "COALESCE(processed_at, created_at) < $1",
                        [cutoff],
                    ))
                    .order_by(reports::Column::Id, Order::Asc)
                    .limit(batch)
                    .to_owned(),
            ),
        )
        .exec(db)
        .await?
        .rows_affected)
}

/// An Executions table one retention step expires, and its owner's column.
struct Executions {
    /// The table's name.
    table: &'static str,
    /// The column naming the Test or Job that owns a row.
    owner_column: &'static str,
}

/// The Tests' Executions.
const TEST_EXECUTIONS: Executions = Executions {
    table: "test_executions",
    owner_column: "test_case_id",
};

/// The Jobs' Executions.
const JOB_EXECUTIONS: Executions = Executions {
    table: "job_executions",
    owner_column: "job_id",
};

/// Deletes one batch of old Executions, naming the Tests or Jobs that owned them.
///
/// The owners are read before the delete, because a deleted row no longer names
/// one; they are what the round rescores.
#[tracing::instrument(target = "flakeradar_otel", name = "expire executions", skip_all, fields(db.operation.name = "expire executions"))]
async fn expire_executions(
    db: &impl ConnectionTrait,
    executions: &Executions,
    cutoff: DateTimeWithTimeZone,
    batch: u64,
) -> Result<(u64, Vec<i32>), DbError> {
    let table = executions.table;
    let owner = executions.owner_column;
    let mut ids: Vec<i64> = Vec::new();
    let expired = format!("SELECT id FROM {table} WHERE created_at < $1 ORDER BY id ASC LIMIT $2");
    for row in rows(db, expired, vec![Value::from(cutoff), Value::from(batch)]).await? {
        ids.push(get(&row, "id")?);
    }
    if ids.is_empty() {
        return Ok((0, Vec::new()));
    }
    let owners_sql = format!(
        "SELECT DISTINCT {owner} AS owner FROM {table} WHERE id = ANY($1::BIGINT[]) ORDER BY {owner}"
    );
    let mut owners: Vec<i32> = Vec::new();
    for row in rows(db, owners_sql, vec![bigint_array(&ids)]).await? {
        owners.push(get(&row, "owner")?);
    }
    owners.sort_unstable();
    let deleted = format!("DELETE FROM {table} WHERE id = ANY($1::BIGINT[])");
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            deleted,
            vec![bigint_array(&ids)],
        ))
        .await?;
    Ok((result.rows_affected(), owners))
}

/// Deletes one batch of Runs old enough to expire and left with no Execution.
#[tracing::instrument(target = "flakeradar_otel", name = "delete empty runs", skip_all, fields(db.operation.name = "delete empty runs"))]
async fn delete_empty_runs(
    db: &impl ConnectionTrait,
    cutoff: DateTimeWithTimeZone,
    batch: u64,
) -> Result<u64, DbError> {
    Ok(test_runs::Entity::delete_many()
        .filter(
            test_runs::Column::Id.in_subquery(
                Query::select()
                    .column(test_runs::Column::Id)
                    .from(test_runs::Entity)
                    .and_where(test_runs::Column::CreatedAt.lt(cutoff))
                    .and_where(
                        Expr::exists(
                            Query::select()
                                .expr(Expr::val(1))
                                .from(test_executions::Entity)
                                .and_where(
                                    Expr::col((
                                        test_executions::Entity,
                                        test_executions::Column::TestRunId,
                                    ))
                                    .eq(Expr::col((test_runs::Entity, test_runs::Column::Id))),
                                )
                                .to_owned(),
                        )
                        .not(),
                    )
                    .order_by(test_runs::Column::Id, Order::Asc)
                    .limit(batch)
                    .to_owned(),
            ),
        )
        .exec(db)
        .await?
        .rows_affected)
}

/// A Score-history table one retention step expires, and its owner's column.
struct History {
    /// The table's name.
    table: &'static str,
    /// The column naming the Test or Job that owns a row.
    owner_column: &'static str,
}

/// The Tests' Score history.
const TEST_HISTORY: History = History {
    table: "test_score_history",
    owner_column: "test_case_id",
};

/// The Jobs' Score history.
const JOB_HISTORY: History = History {
    table: "job_score_history",
    owner_column: "job_id",
};

/// Deletes one batch of Score history rows by their (owner, day) key.
#[tracing::instrument(target = "flakeradar_otel", name = "delete history", skip_all, fields(db.operation.name = "delete history"))]
async fn delete_history(
    db: &impl ConnectionTrait,
    history: &History,
    cutoff: NaiveDate,
    batch: u64,
) -> Result<u64, DbError> {
    let table = history.table;
    let owner = history.owner_column;
    let sql = format!(
        "DELETE FROM {table} WHERE ({owner}, day) IN ( \
           SELECT {owner}, day FROM {table} WHERE day < $1 ORDER BY day ASC LIMIT $2)"
    );
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            vec![Value::from(cutoff), Value::from(batch)],
        ))
        .await?;
    Ok(result.rows_affected())
}

/// Rescores what lost Executions, answering how many Notifications that dropped.
///
/// A Test with no Executions left scores 0 and leaves the leaderboard, and one
/// with Executions left is scored on what remains. Losing old Executions is not
/// news, so the Notifications this would send are counted and dropped (ADR 0009).
#[tracing::instrument(target = "flakeradar_otel", name = "drop silent tier changes", skip_all, fields(db.operation.name = "drop silent tier changes"))]
async fn drop_silent_tier_changes(
    db: &impl ConnectionTrait,
    stale_tests: &[i32],
    stale_jobs: &[i32],
    processing: &ProcessingSettings,
) -> Result<u64, DbError> {
    let mut dropped = 0usize;
    if !stale_tests.is_empty() {
        dropped += rescore(db, EntityKind::Test, stale_tests, None, processing)
            .await?
            .len();
    }
    if !stale_jobs.is_empty() {
        dropped += rescore(db, EntityKind::Job, stale_jobs, None, processing)
            .await?
            .len();
    }
    if dropped > 0 {
        info!(
            name: "retention.notifications_dropped",
            dropped,
            "Prune dropped Notifications",
        );
    }
    Ok(u64::try_from(dropped).unwrap_or(u64::MAX))
}

/// Deletes the expired backlog in committed batches, stopping at the time budget.
///
/// Every round is committed before the next one starts, so a later failure
/// cannot roll back the rows already deleted. Running out of budget is a normal
/// return: the caller sees no error and the next interval picks up the rest.
///
/// Each round takes [`crate::PROCESSING_LOCK_KEY`] before it changes rows, so a
/// round and a Report-processing transaction never commit scoring work at the
/// same time. A round that finds the lock taken ends the run and leaves the
/// rest for the next interval.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails, after rolling that
/// round back.
#[tracing::instrument(target = "flakeradar_otel", name = "run prune", skip_all, fields(db.operation.name = "run prune"))]
pub async fn run_prune(
    db: &DatabaseConnection,
    retention: &RetentionSettings,
    processing: &ProcessingSettings,
    monotonic: &dyn MonotonicClock,
) -> Result<PruneResult, DbError> {
    let batch = batch_limit(retention.batch);
    let deadline = monotonic.now() + retention.time_budget_seconds;
    let mut totals = PruneResult::default();
    let mut deferred = false;
    loop {
        let transaction = db.begin().await?;
        let locked = required_one(
            &transaction,
            "SELECT pg_try_advisory_xact_lock($1) AS locked",
            vec![Value::from(crate::PROCESSING_LOCK_KEY)],
            "processing lock",
        )
        .await?;
        if !get::<bool>(&locked, "locked")? {
            transaction.rollback().await?;
            deferred = true;
            break;
        }
        let round = match prune(&transaction, processing.clock.now(), retention, processing).await {
            Ok(round) => round,
            Err(error) => {
                transaction.rollback().await?;
                return Err(error);
            }
        };
        transaction.commit().await?;
        totals.accumulate(&round);
        if !round.is_full(batch) {
            break;
        }
        if monotonic.now() >= deadline {
            let budget = retention.time_budget_seconds;
            info!(
                name: "retention.prune.budget_reached",
                budget_seconds = budget,
                "Retention prune hit its budget; the rest waits for the next interval",
            );
            break;
        }
    }
    if deferred {
        info!(
            name: "retention.prune.deferred",
            "Retention prune deferred because a processing transaction holds the lock",
        );
        return Ok(totals);
    }
    let reports = totals.reports;
    let failed_reports = totals.failed_reports;
    let executions = totals.executions;
    let job_executions = totals.job_executions;
    let runs = totals.runs;
    let score_history_rows = totals.score_history();
    let expired_quarantines = totals.expired_quarantines;
    let expired_acknowledgements = totals.expired_acknowledgements;
    let notifications_dropped = totals.notifications_dropped;
    let audit_events = totals.audit_events;
    let audit_read_counts = totals.audit_read_counts;
    let oauth_requests = totals.oauth_requests;
    let oauth_tokens = totals.oauth_tokens;
    let oauth_grants = totals.oauth_grants;
    let oauth_clients = totals.oauth_clients;
    info!(
        name: "retention.prune.finished",
        reports,
        failed_reports,
        executions,
        job_executions,
        runs,
        score_history_rows,
        expired_quarantines,
        expired_acknowledgements,
        notifications_dropped,
        audit_events,
        audit_read_counts,
        oauth_requests,
        oauth_tokens,
        oauth_grants,
        oauth_clients,
        "Retention prune finished",
    );
    Ok(totals)
}

#[cfg(kani)]
mod proofs;
