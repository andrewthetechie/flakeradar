//! The Report intake job: claim one pending Report, turn it into a Run and its
//! Executions, or into Job executions, and rescore what the Report touched.
//!
//! The claim, the JUnit and Pipeline chains, and the transient-error classifier
//! live here; the rules that recompute a Score live in the rescore module.

// Rust guideline compliant 2026-07-21

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use flakeradar_core::{
    defaults,
    dto::PipelineReportIn,
    execution::{self, ExecutionError, ExecutionPlan, PlanCounts},
    model::EntityKind,
    model::JobStatus,
    model::ReportKind,
    model::ReportStatus,
    notify::TierChange,
    parsing::ClassifiedCase,
    parsing::ClassifiedReport,
    parsing::ParseError,
    parsing::classify_report,
    types::Fingerprint,
};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, FromQueryResult,
    IntoActiveModel, QueryFilter, Set, Statement, TransactionSession, TransactionTrait, Value,
};
use serde_json::{Value as JsonValue, json};
use tracing::Instrument as _;

use super::history::DayCounts;
use super::rescore::{self, rescore};
use crate::batching::{chunks, owned_chunks};
use crate::clock::{SharedClock, SystemClock};
use crate::entities::{pipelines, reports, repos, test_cases, test_executions, test_runs};
use crate::error::DbError;
use crate::report_intake::{
    complete_report, fail_report, requeue_report, stored_junit_body, stored_pipeline_report,
    write_report,
};
use crate::sql::{
    execution_status, fingerprint, get, placeholder_list, required_one, rows, value_row,
};

/// The longest error text a failed Report keeps, in code points.
///
/// The text is what `/api/reports/{id}` shows the person who uploaded the file,
/// and it is one line plus the database's own message, so 2000 holds it with
/// room. It is stored in the Report's `error` column, which is `text`, so this
/// bound is the contract's: a longer message is cut with the truncation marker
/// rather than refused, because a failure must always be recorded.
pub const ERROR_MAX: usize = 2000;

/// The settings the processor reads, with the clock the Score history is keyed on.
///
/// The binary's `Settings` builds one of these; the database layer cannot depend
/// on the binary's config module, and a test states only the values it changes.
#[derive(Clone)]
pub struct ProcessingSettings {
    /// How many recent Executions the Flakiness score weighs.
    pub score_window: usize,
    /// The per-step decay of that weight.
    pub score_decay: f64,
    /// Consecutive Default-branch failures at which a Test counts as broken.
    pub broken_streak: i64,
    /// The Flakiness score at or above which a Test or Job counts as flaky.
    pub flake_threshold: f64,
    /// The Flakiness score below which a flaky Test or Job recovers.
    pub recover_threshold: f64,
    /// How many retries a transient failure may spend.
    pub max_report_retries: i32,
    /// The share of a Run's Tests that must fail for the Run to be suspected
    /// infrastructure.
    pub infra_fail_share: f64,
    /// The fewest distinct Tests a Run must hold to be judged for suspected
    /// infrastructure at all.
    pub infra_min_tests: i64,
    /// Where "now" and "today" come from.
    pub clock: SharedClock,
    /// The span that covers the work of one claimed Report.
    pub report_span: fn(&reports::Model, Duration) -> ProcessingTrace,
}

/// The span of one claimed Report and its trace context.
///
/// The database layer cannot call OpenTelemetry, so the binary supplies the
/// traceparent its export layer assigns to the span.
pub struct ProcessingTrace {
    /// The span that covers the work of the claimed Report.
    pub span: tracing::Span,
    /// The span's `traceparent`, when its trace is sampled.
    pub traceparent: Option<String>,
}

impl Default for ProcessingTrace {
    fn default() -> Self {
        Self {
            span: tracing::Span::none(),
            traceparent: None,
        }
    }
}

impl fmt::Debug for ProcessingTrace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcessingTrace")
            .field("sampled", &self.traceparent.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for ProcessingSettings {
    fn default() -> Self {
        Self {
            score_window: defaults::SCORE_WINDOW,
            score_decay: defaults::SCORE_DECAY,
            broken_streak: defaults::BROKEN_STREAK,
            flake_threshold: defaults::FLAKE_THRESHOLD,
            recover_threshold: defaults::RECOVER_THRESHOLD,
            max_report_retries: defaults::MAX_REPORT_RETRIES,
            infra_fail_share: defaults::INFRA_FAIL_SHARE,
            infra_min_tests: defaults::INFRA_MIN_TESTS,
            clock: std::sync::Arc::new(SystemClock),
            report_span: no_report_span,
        }
    }
}

/// The span a test without telemetry gets: none at all.
fn no_report_span(_report: &reports::Model, _queue_wait: Duration) -> ProcessingTrace {
    ProcessingTrace::default()
}

/// The Repo and Project names of a claimed Report, read only for a live span.
async fn report_scope(
    db: &impl ConnectionTrait,
    report: &reports::Model,
    span: &tracing::Span,
) -> Result<Option<(String, Option<String>)>, DbError> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT r.name AS repo, p.name AS project FROM repos r \
             LEFT JOIN projects p ON p.id = $2 WHERE r.id = $1",
            [
                Value::from(report.repo_id),
                report.project_id.map_or(Value::Int(None), Value::from),
            ],
        ))
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let repo: String = get(&row, "repo")?;
    let project: Option<String> = get(&row, "project")?;
    span.record("repo", repo.as_str());
    if let Some(project) = project.as_deref() {
        span.record("project", project);
    }
    Ok(Some((repo, project)))
}

impl fmt::Debug for ProcessingSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcessingSettings")
            .field("score_window", &self.score_window)
            .field("score_decay", &self.score_decay)
            .field("broken_streak", &self.broken_streak)
            .field("flake_threshold", &self.flake_threshold)
            .field("recover_threshold", &self.recover_threshold)
            .field("max_report_retries", &self.max_report_retries)
            .field("infra_fail_share", &self.infra_fail_share)
            .field("infra_min_tests", &self.infra_min_tests)
            .finish_non_exhaustive()
    }
}

/// What one `process_next` call did.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessOutcome {
    /// The Report that was claimed.
    pub report_id: i32,
    /// Where the Report stands: `processed`, `failed`, or `pending` after a requeue.
    pub status: ReportStatus,
    /// The Run a JUnit Report became.
    pub run_id: Option<i32>,
    /// The counts stored on a processed Report.
    pub counts: Option<JsonValue>,
    /// The Tests this Report touched, sorted.
    pub touched_test_ids: Vec<i32>,
    /// Why processing failed, when it did.
    pub error: Option<String>,
    /// The Jobs this Report touched, sorted.
    pub touched_job_ids: Vec<i32>,
    /// The Test and Job tier crossings, silent when the Default branch changed.
    pub tier_changes: Vec<TierChange>,
    /// The retries already spent on this Report after a requeue.
    pub retry_count: i32,
    /// The processing trace's `traceparent`, when its trace is sampled.
    pub trace: Option<String>,
    /// The Repo's name, read only when the processing span is enabled.
    pub repo: Option<String>,
    /// The Project's name, read only when the processing trace is enabled.
    pub project: Option<String>,
}

/// A processing failure: whether a retry could succeed, and the text to store.
///
/// Only `process_next` reads it, so it stays inside this module; the caller sees
/// the failure as a stored Report status and message.
///
/// The message is `TypeName: message`, and `TypeName` is the failure class an
/// operator reads: a failed Report's `error` is served by `GET /api/reports` and
/// shown in the dashboard's failed-Report panel, so its shape is part of the
/// wire. The five names are `OperationalError` (a retryable driver failure),
/// `DBAPIError` (a driver failure no retry fixes), `DataError` (a value the
/// stored row could not hold), `ValidationError` (a stored Pipeline body that is
/// not one this server wrote) and `ParseError` (a stored JUnit body that is not
/// JUnit); `RuntimeError` covers a blocking task that did not finish. Nothing
/// branches on the name: whether a failure is retried is [`ProcessError::transient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessError {
    /// True for a failure that may succeed on a later attempt.
    pub transient: bool,
    /// `TypeName: message`, capped at [`ERROR_MAX`].
    pub message: String,
}

impl ProcessError {
    /// A failure that no retry can fix.
    #[must_use]
    fn permanent(message: impl Into<String>) -> Self {
        Self {
            transient: false,
            message: message.into(),
        }
    }
}

impl From<DbError> for ProcessError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Database(error) => {
                let transient = transient_db_error(&error);
                let name = if transient {
                    "OperationalError"
                } else {
                    "DBAPIError"
                };
                Self {
                    transient,
                    message: format!("{name}: {error}"),
                }
            }
            other => Self::permanent(format!("DataError: {other}")),
        }
    }
}

impl From<DbErr> for ProcessError {
    fn from(error: DbErr) -> Self {
        Self::from(DbError::Database(error))
    }
}

impl From<ParseError> for ProcessError {
    fn from(error: ParseError) -> Self {
        Self::permanent(format!("ParseError: {error}"))
    }
}

impl From<ExecutionError> for ProcessError {
    fn from(error: ExecutionError) -> Self {
        Self::permanent(error.to_string())
    }
}

/// SQLSTATE classes a retry may survive: connection, insufficient resources and
/// operator intervention, plus serialization failure and deadlock.
fn transient_sqlstate(code: &str) -> bool {
    code.starts_with("08")
        || code.starts_with("53")
        || code.starts_with("57")
        || code == "40001"
        || code == "40P01"
}

/// Whether a driver error belongs to the family a retry can survive: a dropped
/// connection, a pool timeout or a transient SQLSTATE.
fn transient_db_error(error: &DbErr) -> bool {
    use sea_orm::RuntimeErr;
    use sea_orm::sqlx::error::Error as SqlxError;

    let runtime = match error {
        DbErr::Conn(error) | DbErr::Exec(error) | DbErr::Query(error) => error,
        DbErr::ConnectionAcquire(_) => return true,
        _ => return false,
    };
    let RuntimeErr::SqlxError(error) = runtime else {
        return false;
    };
    match error.as_ref() {
        SqlxError::Io(_) | SqlxError::PoolTimedOut | SqlxError::PoolClosed => true,
        SqlxError::Database(database) => database
            .code()
            .is_some_and(|code| transient_sqlstate(code.as_ref())),
        _ => false,
    }
}

/// Locks the oldest pending Report for this transaction (`FOR UPDATE SKIP LOCKED`).
///
/// Only this query skips a locked row: the rest of the transaction must wait for
/// an admin delete of the Report's Repo or Project.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the claim or a row read fails.
pub async fn claim_next_report(
    db: &impl ConnectionTrait,
) -> Result<Option<reports::Model>, DbError> {
    let statement = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT * FROM reports WHERE status = $1 ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED",
        [Value::from(ReportStatus::Pending.as_str())],
    );
    match db.query_one_raw(statement).await? {
        Some(row) => Ok(Some(reports::Model::from_query_result(&row, "")?)),
        None => Ok(None),
    }
}

/// The counts a processed Report stores.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    passed: i64,
    failed: i64,
    error: i64,
    skipped: i64,
    retried: i64,
    duplicate: i64,
}

impl Counts {
    /// The JSON a JUnit Report stores.
    fn junit_json(self) -> JsonValue {
        json!({
            "passed": self.passed,
            "failed": self.failed,
            "error": self.error,
            "skipped": self.skipped,
            "retried": self.retried,
        })
    }

    /// The JSON a Pipeline Report stores.
    fn pipeline_json(self) -> JsonValue {
        json!({
            "passed": self.passed,
            "failed": self.failed,
            "skipped": self.skipped,
            "duplicate": self.duplicate,
        })
    }
}

/// Records `report.outcome = aborted` if processing ends before an outcome.
struct OutcomeGuard<'a> {
    span: &'a tracing::Span,
    recorded: bool,
}

impl OutcomeGuard<'_> {
    fn record(&mut self, outcome: &'static str) {
        self.span.record("report.outcome", outcome);
        self.recorded = true;
    }
}

impl Drop for OutcomeGuard<'_> {
    fn drop(&mut self) {
        if !self.recorded {
            self.span.record("report.outcome", "aborted");
        }
    }
}

/// What the processing lock attempt and claim found.
enum ClaimNext {
    /// The oldest pending Report, held FOR UPDATE.
    Report(Box<reports::Model>),
    /// The queue held no pending Report.
    Empty,
    /// Another processing transaction held the lock.
    Deferred,
}

/// Takes the transaction's processing lock and claims the oldest pending Report.
async fn claim_next_with_lock(db: &impl ConnectionTrait) -> Result<ClaimNext, DbError> {
    let locked = required_one(
        db,
        "SELECT pg_try_advisory_xact_lock($1) AS locked",
        vec![Value::from(crate::PROCESSING_LOCK_KEY)],
        "processing lock",
    )
    .await?;
    if !get::<bool>(&locked, "locked")? {
        return Ok(ClaimNext::Deferred);
    }
    Ok(match claim_next_report(db).await? {
        Some(report) => ClaimNext::Report(Box::new(report)),
        None => ClaimNext::Empty,
    })
}

/// What one processing transaction attempted.
#[derive(Debug)]
pub enum ProcessAttempt {
    /// One Report was claimed and its processing outcome recorded.
    Outcome(Box<ProcessOutcome>),
    /// The queue held no pending Report.
    Empty,
    /// Another transaction held [`crate::PROCESSING_LOCK_KEY`].
    Deferred,
}

/// Claims and processes the oldest pending Report, or answers `None`.
///
/// `None` means the queue is empty or another processing transaction holds
/// the processing lock; [`process_next_attempt`] tells them apart.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the claim, the commit or the terminal
/// Report write fails. A processing error is reported in [`ProcessOutcome`].
pub async fn process_next(
    db: &(impl ConnectionTrait + TransactionTrait),
    settings: &ProcessingSettings,
) -> Result<Option<ProcessOutcome>, DbError> {
    Ok(match process_next_attempt(db, settings).await? {
        ProcessAttempt::Outcome(outcome) => Some(*outcome),
        ProcessAttempt::Empty | ProcessAttempt::Deferred => None,
    })
}

/// Claims and processes the oldest pending Report, keeping a busy lock apart.
///
/// The work runs in a SAVEPOINT: on any error it is rolled back and, in the same
/// outer transaction, the Report is either requeued for a retry or permanently
/// marked failed, so one bad Report can never block the queue.
///
/// The transaction first takes [`crate::PROCESSING_LOCK_KEY`] with
/// `pg_try_advisory_xact_lock`. If another transaction holds it, no Report is
/// claimed, no retry is spent, and the caller sees [`ProcessAttempt::Deferred`].
///
/// # Errors
///
/// Returns [`DbError::Database`] when the claim, the commit or the terminal
/// Report write fails. A processing error is reported in [`ProcessAttempt`].
pub async fn process_next_attempt(
    db: &(impl ConnectionTrait + TransactionTrait),
    settings: &ProcessingSettings,
) -> Result<ProcessAttempt, DbError> {
    let transaction = db.begin().await?;
    let mut report = match claim_next_with_lock(&transaction).await? {
        ClaimNext::Report(report) => *report,
        ClaimNext::Empty => {
            transaction.rollback().await?;
            return Ok(ProcessAttempt::Empty);
        }
        ClaimNext::Deferred => {
            transaction.rollback().await?;
            return Ok(ProcessAttempt::Deferred);
        }
    };
    process_claimed_report(transaction, &mut report, settings).await
}

/// Processes one claimed Report inside `transaction` and answers the outcome.
async fn process_claimed_report<T>(
    transaction: T,
    report: &mut reports::Model,
    settings: &ProcessingSettings,
) -> Result<ProcessAttempt, DbError>
where
    T: ConnectionTrait + TransactionTrait<Transaction = T> + TransactionSession + Send + Sync,
{
    let queue_wait = (settings.clock.now() - report.created_at)
        .to_std()
        .unwrap_or(Duration::ZERO);
    let trace = (settings.report_span)(report, queue_wait);
    let processing_span = trace.span.clone();
    let mut outcome_guard = OutcomeGuard {
        span: &processing_span,
        recorded: false,
    };
    let scope = if trace.span.is_disabled() {
        None
    } else {
        match report_scope(&transaction, report, &trace.span).await {
            Ok(found) => found,
            Err(error) => {
                outcome_guard.record("error");
                return Err(error);
            }
        }
    };
    let answer: Result<ProcessOutcome, DbError> = async {
        let savepoint = transaction.begin().await?;
        match process_report(&savepoint, report, settings).await {
            Ok(outcome) => {
                savepoint.commit().await?;
                transaction.commit().await?;
                Ok(outcome)
            }
            Err(error) => {
                savepoint.rollback().await?;
                let message: String = error.message.chars().take(ERROR_MAX).collect();
                if error.transient
                    && i64::from(report.retry_count) < i64::from(settings.max_report_retries)
                {
                    requeue_report(report, Some(&message));
                    let retry_count = report.retry_count;
                    write_report(report, &transaction).await?;
                    transaction.commit().await?;
                    return Ok(ProcessOutcome {
                        report_id: report.id,
                        status: ReportStatus::Pending,
                        run_id: None,
                        counts: None,
                        touched_test_ids: Vec::new(),
                        error: Some(message),
                        touched_job_ids: Vec::new(),
                        tier_changes: Vec::new(),
                        retry_count,
                        trace: None,
                        repo: None,
                        project: None,
                    });
                }
                let now = settings.clock.now();
                fail_report(report, now, &message);
                write_report(report, &transaction).await?;
                transaction.commit().await?;
                Ok(ProcessOutcome {
                    report_id: report.id,
                    status: ReportStatus::Failed,
                    run_id: None,
                    counts: None,
                    touched_test_ids: Vec::new(),
                    error: Some(message),
                    touched_job_ids: Vec::new(),
                    tier_changes: Vec::new(),
                    retry_count: report.retry_count,
                    trace: None,
                    repo: None,
                    project: None,
                })
            }
        }
    }
    .instrument(processing_span.clone())
    .await;
    let outcome_word = match &answer {
        Ok(outcome) => outcome_word(outcome),
        Err(_) => "error",
    };
    outcome_guard.record(outcome_word);
    let outcome = answer?;
    let (repo, project) = match scope {
        Some((repo, project)) => (Some(repo), project),
        None => (None, None),
    };
    Ok(ProcessAttempt::Outcome(Box::new(ProcessOutcome {
        trace: trace.traceparent,
        repo,
        project,
        ..outcome
    })))
}

/// The `report.outcome` word of one processing outcome.
const fn outcome_word(outcome: &ProcessOutcome) -> &'static str {
    match outcome.status {
        ReportStatus::Processed => "processed",
        ReportStatus::Failed => "failed",
        ReportStatus::Pending => "requeued",
    }
}

/// What one processed Report contributed: the Run, the counts and what it touched.
struct Scored {
    run_id: Option<i32>,
    counts: JsonValue,
    touched_test_ids: Vec<i32>,
    touched_job_ids: Vec<i32>,
    tier_changes: Vec<TierChange>,
}

/// Persists one claimed Report. The caller owns the transaction.
///
/// Both kinds take the same shape of steps — read the stored payload, store what
/// the Report carries, rescore what it touched — and share [`finish_report`],
/// which is its completion.
async fn process_report(
    db: &impl ConnectionTrait,
    report: &mut reports::Model,
    settings: &ProcessingSettings,
) -> Result<ProcessOutcome, ProcessError> {
    if report.kind == ReportKind::Pipeline.as_str() {
        return process_pipeline_report(db, report, settings).await;
    }
    process_junit_report(db, report, settings).await
}

/// Persists one JUnit Report: parse, store the Run and its Executions, rescore.
async fn process_junit_report(
    db: &impl ConnectionTrait,
    report: &mut reports::Model,
    settings: &ProcessingSettings,
) -> Result<ProcessOutcome, ProcessError> {
    let parsed = parse_report(report).await?;
    let now = settings.clock.now();
    // A reported Default branch changes the Repo, so apply it before inserting
    // anything: every Test in the Repo is rescored under the new value.
    let branch_changed =
        apply_default_branch(db, report.repo_id, report.default_branch.as_deref()).await?;
    write_project_root(db, report).await?;
    let project_id = report
        .project_id
        .ok_or_else(|| ProcessError::permanent("DataError: a JUnit Report has no Project"))?;
    let run_id = store_run(db, report, project_id, now).await?;
    let built = build_executions(db, parsed, project_id, run_id, now).await?;
    store_executions(db, built.executions, &built.latest, now).await?;
    // Most of a large Run failing together is the runner's problem, not a hundred
    // flaky Tests, so the Run is flagged before the rescore that reads the flag.
    mark_infra_suspect(db, run_id, &built.latest, settings).await?;

    // The ids are ordered by id, not by where a Test first appeared in the
    // report, because they set `touched_test_ids` and the order the Tier changes
    // are emitted in.
    let mut touched: Vec<i32> = built.latest.iter().map(|row| row.id).collect();
    touched.sort_unstable();
    let mut tier_changes = rescore(
        db,
        EntityKind::Test,
        &touched,
        Some(&built.day_counts),
        settings,
    )
    .await?;
    if branch_changed {
        rescore::rescore_repo(db, report.repo_id, settings).await?;
    }
    // A linked JUnit report explains (or un-explains) Job failures: rescore the
    // Jobs that carry this ci_job_id, so arrival order does not matter.
    let mut touched_job_ids = Vec::new();
    if let Some(ci_job_id) = report.ci_job_id.clone() {
        let (job_ids, job_changes) =
            rescore::rescore_jobs_for_ci_job_id(db, report.repo_id, &ci_job_id, settings).await?;
        touched_job_ids = job_ids;
        tier_changes.extend(job_changes);
    }

    let scored = Scored {
        run_id: Some(run_id),
        counts: built.counts.junit_json(),
        touched_test_ids: touched,
        touched_job_ids,
        tier_changes,
    };
    finish_report(db, report, now, scored, branch_changed).await
}

/// Completes one processed Report and answers what it did.
///
/// A Default-branch change rescored the whole Repo, so its Tier changes stay
/// silent wherever they came from (ADR 0009).
#[tracing::instrument(target = "flakeradar_otel", name = "finish report", skip_all, fields(db.operation.name = "finish report"))]
async fn finish_report(
    db: &impl ConnectionTrait,
    report: &mut reports::Model,
    now: DateTimeWithTimeZone,
    scored: Scored,
    branch_changed: bool,
) -> Result<ProcessOutcome, ProcessError> {
    let Scored {
        run_id,
        counts,
        touched_test_ids,
        touched_job_ids,
        tier_changes,
    } = scored;
    complete_report(report, now, run_id, counts.clone());
    write_report(report, db).await?;
    Ok(ProcessOutcome {
        report_id: report.id,
        status: ReportStatus::Processed,
        run_id,
        counts: Some(counts),
        touched_test_ids,
        error: None,
        touched_job_ids,
        tier_changes: if branch_changed {
            Vec::new()
        } else {
            tier_changes
        },
        retry_count: report.retry_count,
        trace: None,
        repo: None,
        project: None,
    })
}

/// Parses and classifies the stored JUnit body off the async thread.
///
/// The body moves to the blocking thread, because the parser owns the bytes it
/// reads and the row keeps its own copy for the status write.
#[tracing::instrument(target = "flakeradar_otel", name = "parse report", skip_all, fields(db.operation.name = "parse report"))]
async fn parse_report(report: &reports::Model) -> Result<ClassifiedReport, ProcessError> {
    let (body, line_base) = stored_junit_body(report);
    let body = body.to_vec();
    let span = tracing::Span::current();
    let parsed = tokio::task::spawn_blocking(move || {
        let _entered = span.enter();
        classify_report(&body, i64::from(line_base))
    })
    .await
    .map_err(|error| ProcessError::permanent(format!("RuntimeError: {error}")))?;
    Ok(parsed?)
}

/// Writes the Project root the Report named, when it differs from the stored one.
#[tracing::instrument(target = "flakeradar_otel", name = "write project root", skip_all, fields(db.operation.name = "write project root"))]
async fn write_project_root(
    db: &impl ConnectionTrait,
    report: &reports::Model,
) -> Result<(), ProcessError> {
    let Some(root) = &report.root else {
        return Ok(());
    };
    // Write only when the value actually changes, so a run of Reports with the
    // same root never rewrites (and briefly locks) the Project row.
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE projects SET root = $1 WHERE id = $2 AND root <> $1",
        [Value::from(root.clone()), Value::from(report.project_id)],
    ))
    .await?;
    Ok(())
}

/// Stores the Run this Report becomes, and answers its id.
#[tracing::instrument(target = "flakeradar_otel", name = "store run", skip_all, fields(db.operation.name = "store run"))]
async fn store_run(
    db: &impl ConnectionTrait,
    report: &reports::Model,
    project_id: i32,
    now: DateTimeWithTimeZone,
) -> Result<i32, ProcessError> {
    let run = test_runs::Entity::insert(test_runs::ActiveModel {
        project_id: Set(project_id),
        commit_sha: Set(report.commit_sha.clone()),
        branch: Set(report.branch.clone()),
        ci_run_id: Set(report.ci_run_id.clone()),
        created_at: Set(now),
        ci_job_id: Set(report.ci_job_id.clone()),
        ci_run_attempt: Set(report.ci_run_attempt),
        pipeline: Set(report.pipeline.clone()),
        ..Default::default()
    })
    .exec_with_returning(db)
    .await?;
    Ok(run.id)
}

/// Upserts the Report's Tests, then builds its Executions off the async thread.
#[tracing::instrument(target = "flakeradar_otel", name = "build executions", skip_all, fields(db.operation.name = "build executions"))]
async fn build_executions(
    db: &impl ConnectionTrait,
    parsed: ClassifiedReport,
    project_id: i32,
    run_id: i32,
    now: DateTimeWithTimeZone,
) -> Result<BuiltExecutions, ProcessError> {
    let ids = upsert_test_cases(db, project_id, &parsed, now).await?;
    let span = tracing::Span::current();
    tokio::task::spawn_blocking(move || -> Result<BuiltExecutions, ProcessError> {
        let _entered = span.enter();
        let plan = execution::build_executions(&parsed, &ids, run_id, now)?;
        Ok(write_plan(plan, &parsed))
    })
    .await
    .map_err(|error| ProcessError::permanent(format!("RuntimeError: {error}")))?
}

/// Stores this Report's Executions and the Tests' newest status.
#[tracing::instrument(target = "flakeradar_otel", name = "store executions", skip_all, fields(db.operation.name = "store executions"))]
async fn store_executions(
    db: &impl ConnectionTrait,
    executions: Vec<test_executions::ActiveModel>,
    latest: &[LatestTest],
    now: DateTimeWithTimeZone,
) -> Result<(), ProcessError> {
    for chunk in owned_chunks(executions) {
        test_executions::Entity::insert_many(chunk)
            .exec_without_returning(db)
            .await?;
    }
    update_latest_tests(db, latest, now).await?;
    Ok(())
}

/// Flags a Run whose Tests mostly failed as suspected infrastructure.
///
/// Both limits come from [`ProcessingSettings`]: the Run must hold at least
/// `infra_min_tests` distinct Tests, and at least `infra_fail_share` of them must
/// have failed or errored on their last attempt, so a Test that recovered on retry
/// does not count against it. The flag alone changes nothing the caller can see:
/// `test_window_rows_sql` leaves the Run's Executions out of the Test scoring
/// window, which is what keeps the flip score, the Proven flake count and the
/// streaks off a bad runner. The Executions stay stored, counted and
/// listed. A Run under the floor is never judged, because a small suite that fails
/// entirely most likely has a broken Test.
#[tracing::instrument(target = "flakeradar_otel", name = "mark infra suspect", skip_all, fields(db.operation.name = "mark infra suspect"))]
async fn mark_infra_suspect(
    db: &impl ConnectionTrait,
    run_id: i32,
    latest: &[LatestTest],
    settings: &ProcessingSettings,
) -> Result<(), ProcessError> {
    // The floor is checked first, so a Run under it never reaches the division.
    let distinct = i64::try_from(latest.len()).unwrap_or(i64::MAX);
    if distinct < settings.infra_min_tests {
        return Ok(());
    }
    let mut failing = 0_i64;
    for row in latest {
        if execution_status(&row.last_status)?.is_failing() {
            failing += 1;
        }
    }
    // A Run holds at most one Test per Report row, far below 2^52, so both casts
    // are exact.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Execution counts, far below 2^52"
    )]
    let share = failing as f64 / distinct as f64;
    if share < settings.infra_fail_share {
        return Ok(());
    }
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE test_runs SET infra_suspect = true WHERE id = $1",
        [Value::from(run_id)],
    ))
    .await?;
    Ok(())
}

/// One Report's Executions as they are built, before they are stored.
struct BuiltExecutions {
    /// The rows to insert, in Report order.
    executions: Vec<test_executions::ActiveModel>,
    /// The counts a processed Report stores.
    counts: Counts,
    /// Each Test's newest occurrence in the Report.
    latest: Vec<LatestTest>,
    /// What the day added to each Test's Score history.
    day_counts: BTreeMap<i32, DayCounts>,
}

/// Writes one Report's plan into the rows the ingest stores.
///
/// The plan answers one entry per case, in Report order, so each row's
/// `failure_category` comes from the case the plan was built from: the category
/// is the Report's own judgement, not something the plan carries. `created_at`
/// is likewise answered by the plan, which echoes the `now` it was built with,
/// so every row of the Run carries the one instant.
fn write_plan(plan: ExecutionPlan, report: &ClassifiedReport) -> BuiltExecutions {
    let run_id = plan.run_id;
    let now = plan.now;
    let executions = plan
        .executions
        .into_iter()
        .zip(&report.cases)
        .map(|(row, reported)| test_executions::ActiveModel {
            test_case_id: Set(row.test_case_id),
            test_run_id: Set(run_id),
            status: Set(row.status.as_str().to_owned()),
            duration: Set(row.duration),
            message: Set(row.message),
            details: Set(row.details),
            attempt: Set(row.attempt),
            failure_category: Set(reported.category.map(|kind| kind.as_str().to_owned())),
            created_at: Set(now),
            ..Default::default()
        })
        .collect();
    let latest = plan
        .latest
        .into_iter()
        .map(|row| LatestTest {
            id: row.test_case_id,
            last_status: row.last_status.as_str().to_owned(),
            file: row.file,
            line: row.line,
        })
        .collect();
    let PlanCounts {
        passed,
        failed,
        error,
        skipped,
        retried,
        duplicate,
    } = plan.counts;
    BuiltExecutions {
        executions,
        counts: Counts {
            passed,
            failed,
            error,
            skipped,
            retried,
            duplicate,
        },
        latest,
        day_counts: plan
            .day_counts
            .into_iter()
            .map(|(id, (executions, failures))| {
                (
                    id,
                    DayCounts {
                        executions,
                        failures,
                    },
                )
            })
            .collect(),
    }
}

/// A Test's newest Report occurrence, the row the bulk update writes.
#[derive(Debug, Clone)]
struct LatestTest {
    id: i32,
    last_status: String,
    file: Option<String>,
    line: Option<i32>,
}

/// Inserts unseen Tests; returns `{fingerprint: test_case_id}` for all of them.
#[tracing::instrument(target = "flakeradar_otel", name = "upsert tests", skip_all, fields(db.operation.name = "upsert tests"))]
async fn upsert_test_cases(
    db: &impl ConnectionTrait,
    project_id: i32,
    report: &ClassifiedReport,
    now: DateTimeWithTimeZone,
) -> Result<BTreeMap<Fingerprint, i32>, DbError> {
    let first: Vec<&ClassifiedCase> = report
        .first
        .iter()
        .filter_map(|index| report.cases.get(*index))
        .collect();
    let inserted: Vec<test_cases::ActiveModel> = first
        .iter()
        .map(|reported| test_cases::ActiveModel {
            project_id: Set(project_id),
            fingerprint: Set(reported.fingerprint.as_str().to_owned()),
            suite: Set(reported.case.suite.clone()),
            classname: Set(reported.case.classname.clone()),
            name: Set(reported.case.name.clone()),
            last_seen_at: Set(now),
            first_seen_at: Set(now),
            ..Default::default()
        })
        .collect();
    for chunk in owned_chunks(inserted) {
        test_cases::Entity::insert_many(chunk)
            // A conflict on *any* constraint must skip the row, because the
            // unique index and the primary key can both collide. SeaORM's
            // target-less `OnConflict` is that statement, while
            // `on_conflict_do_nothing` would name the primary key only.
            .on_conflict(
                sea_orm::sea_query::OnConflict::new()
                    .do_nothing()
                    .to_owned(),
            )
            .exec_without_returning(db)
            .await?;
    }
    let mut ids = BTreeMap::new();
    for chunk in chunks(&first) {
        let placeholders = placeholder_list(2, chunk.len());
        let sql = format!(
            "SELECT fingerprint, id FROM test_cases WHERE project_id = $1 AND fingerprint IN ({placeholders})"
        );
        let mut values = Vec::with_capacity(chunk.len() + 1);
        values.push(Value::from(project_id));
        values.extend(
            chunk
                .iter()
                .map(|reported| Value::from(reported.fingerprint.as_str().to_owned())),
        );
        for row in rows(db, sql, values).await? {
            ids.insert(
                fingerprint(&get::<String>(&row, "fingerprint")?, "fingerprint")?,
                get::<i32>(&row, "id")?,
            );
        }
    }
    Ok(ids)
}

/// The bulk update of Tests' last status and Location.
#[tracing::instrument(target = "flakeradar_otel", name = "update latest tests", skip_all, fields(db.operation.name = "update latest tests"))]
async fn update_latest_tests(
    db: &impl ConnectionTrait,
    latest: &[LatestTest],
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    for chunk in chunks(latest) {
        let mut values = Vec::with_capacity(chunk.len() * 6);
        let mut placeholders = Vec::with_capacity(chunk.len());
        for (index, row) in chunk.iter().enumerate() {
            let base = index * 6;
            placeholders.push(value_row(base + 1, 6));
            values.extend([
                Value::from(row.id),
                Value::from(row.last_status.clone()),
                Value::from(now),
                Value::from(row.file.is_some()),
                row.file.clone().map_or(Value::String(None), Value::from),
                row.line.map_or(Value::Int(None), Value::from),
            ]);
        }
        let sql = format!(
            "UPDATE test_cases AS t SET \
               last_status = v.last_status, last_seen_at = v.last_seen_at, \
               file = CASE WHEN v.has_file THEN v.file ELSE t.file END, \
               line = CASE WHEN v.has_file THEN v.line ELSE t.line END \
             FROM (VALUES {}) AS v(id, last_status, last_seen_at, has_file, file, line) \
             WHERE t.id = v.id",
            placeholders.join(", ")
        );
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await?;
    }
    Ok(())
}

/// Stores a reported Default branch on the Repo; `true` when it changed.
///
/// A Report that names none never clears a known one.
#[tracing::instrument(target = "flakeradar_otel", name = "apply default branch", skip_all, fields(db.operation.name = "apply default branch"))]
async fn apply_default_branch(
    db: &impl ConnectionTrait,
    repo_id: i32,
    value: Option<&str>,
) -> Result<bool, DbError> {
    let Some(value) = value else {
        return Ok(false);
    };
    let Some(repo) = repos::Entity::find_by_id(repo_id).one(db).await? else {
        return Ok(false);
    };
    if repo.default_branch.as_deref() == Some(value) {
        return Ok(false);
    }
    let mut active = repo.into_active_model();
    active.default_branch = Set(Some(value.to_owned()));
    active.update(db).await?;
    Ok(true)
}

/// Persists one Pipeline report as Job executions. The caller owns the transaction.
async fn process_pipeline_report(
    db: &impl ConnectionTrait,
    report: &mut reports::Model,
    settings: &ProcessingSettings,
) -> Result<ProcessOutcome, ProcessError> {
    let pipeline = stored_pipeline_report(report)
        .map_err(|error| ProcessError::permanent(format!("ValidationError: {error}")))?;
    let now = settings.clock.now();
    let branch_changed =
        apply_default_branch(db, report.repo_id, pipeline.default_branch.as_deref()).await?;
    let (job_ids, flag_changed) = upsert_pipeline_jobs(db, report.repo_id, &pipeline, now).await?;
    let (mut new_counts, jobs_with_new_exec, day_counts) =
        insert_pipeline_job_executions(db, &pipeline, &job_ids, now).await?;
    update_job_last_status(db, &pipeline, &job_ids, &jobs_with_new_exec, now).await?;

    let touched_job_ids: Vec<i32> = jobs_with_new_exec.union(&flag_changed).copied().collect();
    let tier_changes = rescore(
        db,
        EntityKind::Job,
        &touched_job_ids,
        Some(&day_counts),
        settings,
    )
    .await?;
    if branch_changed {
        rescore::rescore_repo(db, report.repo_id, settings).await?;
    }
    new_counts.duplicate = i64::try_from(pipeline.jobs.len()).unwrap_or(i64::MAX)
        - (new_counts.passed + new_counts.failed + new_counts.skipped);
    let scored = Scored {
        run_id: None,
        counts: new_counts.pipeline_json(),
        touched_test_ids: Vec::new(),
        touched_job_ids,
        tier_changes,
    };
    finish_report(db, report, now, scored, branch_changed).await
}

/// Upserts the report's Pipeline and Jobs, returning every Job id by name and
/// the Jobs whose `summary` flag this report changed.
#[tracing::instrument(target = "flakeradar_otel", name = "store pipeline jobs", skip_all, fields(db.operation.name = "store pipeline jobs"))]
async fn upsert_pipeline_jobs(
    db: &impl ConnectionTrait,
    repo_id: i32,
    payload: &PipelineReportIn,
    now: DateTimeWithTimeZone,
) -> Result<(BTreeMap<String, i32>, BTreeSet<i32>), ProcessError> {
    pipelines::Entity::insert(pipelines::ActiveModel {
        repo_id: Set(repo_id),
        provider: Set(payload.provider.clone()),
        name: Set(payload.pipeline.clone()),
        created_at: Set(now),
        ..Default::default()
    })
    .on_conflict(
        sea_orm::sea_query::OnConflict::new()
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    let pipeline = pipelines::Entity::find()
        .filter(pipelines::Column::RepoId.eq(repo_id))
        .filter(pipelines::Column::Provider.eq(payload.provider.clone()))
        .filter(pipelines::Column::Name.eq(payload.pipeline.clone()))
        .one(db)
        .await?
        .ok_or_else(|| ProcessError::permanent("DataError: the Pipeline vanished"))?;

    let mut job_names: Vec<String> = payload.jobs.iter().map(|job| job.name.clone()).collect();
    job_names.sort();
    job_names.dedup();
    // A single report names each Job once, so the last `summary` flag wins if a
    // caller ever repeats a name.
    let mut summary_by_name: BTreeMap<String, bool> = BTreeMap::new();
    for job in &payload.jobs {
        summary_by_name.insert(job.name.clone(), job.summary);
    }
    let mut flag_changed: BTreeSet<i32> = BTreeSet::new();
    for chunk in chunks(&job_names) {
        let mut values = Vec::with_capacity(chunk.len() * 4);
        let mut placeholders = Vec::with_capacity(chunk.len());
        for (index, name) in chunk.iter().enumerate() {
            let base = index * 4;
            placeholders.push(value_row(base + 1, 4));
            values.extend([
                Value::from(pipeline.id),
                Value::from(name.clone()),
                Value::from(summary_by_name.get(name).copied().unwrap_or(false)),
                Value::from(now),
            ]);
        }
        // Last-write-wins on `summary`, so a workflow that starts marking a
        // Summary Job is picked up on the next report. RETURNING yields the rows
        // inserted or whose flag actually changed, so a flip rescores even when
        // the report added no new executions.
        let now_placeholder = chunk.len() * 4 + 1;
        let sql = format!(
            "INSERT INTO jobs (pipeline_id, name, summary, last_seen_at, created_at) \
             SELECT v.pipeline_id, v.name, v.summary, v.last_seen_at, ${now_placeholder}::timestamptz \
               FROM (VALUES {}) AS v(pipeline_id, name, summary, last_seen_at) \
             ON CONFLICT ON CONSTRAINT uq_jobs_pipeline_name \
             DO UPDATE SET summary = EXCLUDED.summary \
              WHERE jobs.summary IS DISTINCT FROM EXCLUDED.summary \
             RETURNING id",
            placeholders.join(", ")
        );
        values.push(Value::from(now));
        for row in rows(db, sql, values).await? {
            flag_changed.insert(get(&row, "id")?);
        }
    }

    let mut job_ids: BTreeMap<String, i32> = BTreeMap::new();
    for chunk in chunks(&job_names) {
        let placeholders = placeholder_list(2, chunk.len());
        let sql = format!(
            "SELECT name, id FROM jobs WHERE pipeline_id = $1 AND name IN ({placeholders})"
        );
        let mut values = Vec::with_capacity(chunk.len() + 1);
        values.push(Value::from(pipeline.id));
        values.extend(chunk.iter().map(|name| Value::from(name.clone())));
        for row in rows(db, sql, values).await? {
            job_ids.insert(get(&row, "name")?, get(&row, "id")?);
        }
    }
    Ok((job_ids, flag_changed))
}

/// What storing one Report's Job executions changed.
type InsertedJobExecutions = (Counts, BTreeSet<i32>, BTreeMap<i32, DayCounts>);

/// Inserts the report's Job executions, deduplicated by `(job_id, ci_job_id)`.
///
/// Only brand-new executions count toward scoring and today's history.
#[tracing::instrument(target = "flakeradar_otel", name = "store job executions", skip_all, fields(db.operation.name = "store job executions"))]
async fn insert_pipeline_job_executions(
    db: &impl ConnectionTrait,
    payload: &PipelineReportIn,
    job_ids: &BTreeMap<String, i32>,
    now: DateTimeWithTimeZone,
) -> Result<InsertedJobExecutions, ProcessError> {
    let mut exec_rows: Vec<PipelineExecution> = Vec::with_capacity(payload.jobs.len());
    for job in &payload.jobs {
        let job_id = job_ids.get(&job.name).copied().ok_or_else(|| {
            ProcessError::permanent(format!("DataError: Job {} vanished", job.name))
        })?;
        exec_rows.push(PipelineExecution {
            job_id,
            ci_job_id: job.ci_job_id.clone(),
            ci_run_id: payload.ci_run_id.as_str().to_owned(),
            ci_run_attempt: crate::report_intake::stored_ci_run_attempt(payload.ci_run_attempt),
            commit_sha: payload.commit_sha.clone(),
            branch: payload.branch.clone(),
            status: job.status,
            url: job.url.clone(),
            runner_name: job.runner_name.clone(),
            runner_labels: job.runner_labels.clone(),
            started_at: job.started_at.map(|at| at.fixed_offset()),
            completed_at: job.completed_at.map(|at| at.fixed_offset()),
        });
    }
    let mut new_counts = Counts::default();
    let mut jobs_with_new_exec: BTreeSet<i32> = BTreeSet::new();
    let mut day_counts: BTreeMap<i32, DayCounts> = BTreeMap::new();
    for chunk in chunks(&exec_rows) {
        let (sql, values) = insert_job_executions_sql(chunk, now);
        for row in rows(db, sql, values).await? {
            let job_id: i32 = get(&row, "job_id")?;
            let status: String = get(&row, "status")?;
            jobs_with_new_exec.insert(job_id);
            let Some(status) = JobStatus::parse(&status) else {
                return Err(ProcessError::permanent(format!(
                    "DataError: unknown Job status {status}"
                )));
            };
            match status {
                JobStatus::Passed => new_counts.passed += 1,
                JobStatus::Failed => new_counts.failed += 1,
                JobStatus::Skipped => new_counts.skipped += 1,
            }
            let entry = day_counts.entry(job_id).or_default();
            entry.executions += 1;
            if status == JobStatus::Failed {
                entry.failures += 1;
            }
        }
    }
    Ok((new_counts, jobs_with_new_exec, day_counts))
}

/// The columns one `job_executions` row of the statement below binds.
///
/// It is the width of a `VALUES` row, so it is also the stride of the placeholder
/// numbering: a bind out of step with it lands in the wrong column rather than
/// failing loudly. The row is therefore a fixed-size array typed with this count,
/// which makes a mismatch a compile error. It equals the column list of the
/// `INSERT` in [`insert_job_executions_sql`], and a new column changes both.
const JOB_EXECUTION_COLUMNS: usize = 13;

/// The `INSERT ... ON CONFLICT DO NOTHING RETURNING job_id, status` for one
/// chunk, so only the rows that were actually inserted come back.
fn insert_job_executions_sql(
    chunk: &[PipelineExecution],
    now: DateTimeWithTimeZone,
) -> (String, Vec<Value>) {
    let mut values = Vec::with_capacity(chunk.len() * JOB_EXECUTION_COLUMNS);
    let mut placeholders = Vec::with_capacity(chunk.len());
    for (index, row) in chunk.iter().enumerate() {
        let base = index * JOB_EXECUTION_COLUMNS;
        let row_values: [Value; JOB_EXECUTION_COLUMNS] = [
            Value::from(row.job_id),
            Value::from(row.ci_job_id.clone()),
            Value::from(row.ci_run_id.clone()),
            Value::from(row.ci_run_attempt),
            Value::from(row.commit_sha.clone()),
            Value::from(row.branch.clone()),
            Value::from(row.status.as_str()),
            Value::from(row.url.clone()),
            Value::from(row.runner_name.clone()),
            Value::Json(Some(Box::new(JsonValue::Array(
                row.runner_labels
                    .iter()
                    .map(|label| JsonValue::String(label.clone()))
                    .collect(),
            )))),
            row.started_at
                .map_or(Value::ChronoDateTimeWithTimeZone(None), Value::from),
            row.completed_at
                .map_or(Value::ChronoDateTimeWithTimeZone(None), Value::from),
            Value::from(now),
        ];
        placeholders.push(value_row(base + 1, row_values.len()));
        values.extend(row_values);
    }
    let sql = format!(
        "INSERT INTO job_executions (job_id, ci_job_id, ci_run_id, ci_run_attempt, commit_sha, \
            branch, status, url, runner_name, runner_labels, started_at, completed_at, created_at) \
         VALUES {} \
         ON CONFLICT ON CONSTRAINT uq_job_executions_job_ci_job_id DO NOTHING \
         RETURNING job_id, status",
        placeholders.join(", ")
    );
    (sql, values)
}

/// Writes every Job's last status from the executions this report inserted.
#[tracing::instrument(target = "flakeradar_otel", name = "update job last status", skip_all, fields(db.operation.name = "update job last status"))]
async fn update_job_last_status(
    db: &impl ConnectionTrait,
    payload: &PipelineReportIn,
    job_ids: &BTreeMap<String, i32>,
    jobs_with_new_exec: &BTreeSet<i32>,
    now: DateTimeWithTimeZone,
) -> Result<(), ProcessError> {
    let mut status_by_job: BTreeMap<i32, JobStatus> = BTreeMap::new();
    for job in &payload.jobs {
        if let Some(id) = job_ids.get(&job.name)
            && jobs_with_new_exec.contains(id)
        {
            status_by_job.insert(*id, job.status);
        }
    }
    let rows: Vec<(i32, JobStatus)> = status_by_job.into_iter().collect();
    for chunk in chunks(&rows) {
        let mut values = Vec::with_capacity(chunk.len() * 3);
        let mut placeholders = Vec::with_capacity(chunk.len());
        for (index, (job_id, status)) in chunk.iter().enumerate() {
            let base = index * 3;
            placeholders.push(value_row(base + 1, 3));
            values.extend([
                Value::from(*job_id),
                Value::from(status.as_str()),
                Value::from(now),
            ]);
        }
        let sql = format!(
            "UPDATE jobs AS j SET last_status = v.last_status, last_seen_at = v.last_seen_at \
             FROM (VALUES {}) AS v(id, last_status, last_seen_at) WHERE j.id = v.id",
            placeholders.join(", ")
        );
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await?;
    }
    Ok(())
}

/// One Job execution a Pipeline report is about to insert.
#[derive(Debug, Clone)]
struct PipelineExecution {
    job_id: i32,
    ci_job_id: String,
    ci_run_id: String,
    ci_run_attempt: i32,
    commit_sha: String,
    branch: String,
    status: JobStatus,
    url: String,
    runner_name: String,
    runner_labels: Vec<String>,
    started_at: Option<DateTimeWithTimeZone>,
    completed_at: Option<DateTimeWithTimeZone>,
}

#[cfg(test)]
mod tests {
    //! Error classification needs driver failures no statement of ours raises, so
    //! the arms are checked against the errors a driver reports.

    use std::io;
    use std::sync::Arc;

    use sea_orm::DbErr;
    use sea_orm::error::{ConnAcquireErr, RuntimeErr};
    use sea_orm::sqlx::error::Error as SqlxError;

    use super::{
        ProcessError, apply_default_branch, transient_db_error, transient_sqlstate,
        update_job_last_status,
    };
    use crate::error::DbError;

    /// A statement failure, wrapped the way the driver returns one.
    fn driver(error: SqlxError) -> DbErr {
        DbErr::Exec(RuntimeErr::SqlxError(Arc::new(error)))
    }

    #[test]
    fn a_transient_failure_is_the_connection_and_the_transient_sqlstates() {
        assert!(transient_db_error(&DbErr::ConnectionAcquire(
            ConnAcquireErr::Timeout
        )));
        assert!(transient_db_error(&DbErr::ConnectionAcquire(
            ConnAcquireErr::ConnectionClosed
        )));
        assert!(transient_db_error(&driver(SqlxError::PoolTimedOut)));
        assert!(transient_db_error(&driver(SqlxError::PoolClosed)));
        assert!(transient_db_error(&driver(SqlxError::Io(
            io::Error::other("connection reset")
        ))));
    }

    #[test]
    fn every_other_failure_is_permanent() {
        assert!(!transient_db_error(&DbErr::RecordNotFound(
            "Report".to_owned()
        )));
        assert!(!transient_db_error(&DbErr::Exec(RuntimeErr::Internal(
            "boom".to_owned()
        ))));
        assert!(!transient_db_error(&driver(SqlxError::Configuration(
            "no such DSN".to_owned().into()
        ))));
        assert!(!transient_db_error(&driver(SqlxError::Protocol(
            "57014: statement timeout".to_owned()
        ))));
    }

    #[test]
    fn a_transient_sqlstate_is_the_three_classes_and_the_two_codes() {
        for code in ["08006", "53300", "57014", "40001", "40P01"] {
            assert!(transient_sqlstate(code), "{code}");
        }
        for code in ["23514", "42601", "4000", "40P0"] {
            assert!(!transient_sqlstate(code), "{code}");
        }
    }

    #[test]
    fn a_failure_outside_the_database_is_a_permanent_data_error() {
        let error = ProcessError::from(DbError::NotPostgres);
        assert!(!error.transient);
        assert!(
            error.message.starts_with("DataError: "),
            "{}",
            error.message
        );
    }

    #[tokio::test]
    async fn a_row_that_is_gone_is_left_alone() {
        let db = flakeradar_test_support::TestDb::new()
            .await
            .expect("a test database");
        let changed = apply_default_branch(db.connection(), 999_999, Some("main"))
            .await
            .expect("a Repo that is gone is no error");
        assert!(!changed);

        let payload = serde_json::from_value(serde_json::json!({
            "repo": "acme/app", "provider": "ci", "pipeline": "p", "commit_sha": "a",
            "branch": "main",
            "jobs": [{"ci_job_id": "1", "name": "gone", "status": "passed"}]
        }))
        .expect("a payload");
        // No Job id is known for the name, so nothing is written.
        update_job_last_status(
            &flakeradar_test_support::unavailable_pool().await,
            &payload,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeSet::new(),
            chrono::Utc::now().fixed_offset(),
        )
        .await
        .expect("no statement is needed");
    }
}
