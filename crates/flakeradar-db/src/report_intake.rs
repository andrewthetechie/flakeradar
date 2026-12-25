//! Report intake (ADR 0002, accept-then-process): the pending Report row.
//!
//! Free functions over the entities. This module owns how a pending Report row
//! looks per kind
//! (body and its digest) and the JUnit duplicate identity, reads a stored body
//! back per kind — including the rule that a NULL `line_base` reads as 1 — and
//! holds the queue transitions a processor applies to a row. It also serves the
//! queue reads: one Report with its names, the pending and failed counts, and the
//! newest Reports a page lists. The accept behaviours own their unit of work:
//! each begins one transaction, inserts within it, and is the only place its rows
//! are committed or rolled back. The two manual writes over a stored row — retry
//! and dismiss — share one Failed guard and write one statement each. The field
//! transitions stay commit-free: the processor that applies them owns that
//! transaction.

// Rust guideline compliant 2026-07-21

use chrono::Utc;
use flakeradar_core::{
    auth::{AuditOutcome, Caller, Scope as AccessScope},
    dto::IngestAccepted,
    dto::PipelineReportIn,
    dto::ReportOut,
    dto::ReportSummaryOut,
    helpers::body_digest,
    model::ReportKind,
    model::ReportStatus,
};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult as _,
    IntoActiveModel, JsonValue, Set, Statement, TransactionSession, TransactionTrait, Value,
};

use crate::audit::{self, AuditRecord};
use crate::entities::reports;
use crate::error::DbError;
use crate::identity::{get_or_create_project, get_or_create_repo};
use crate::reads::apply_access;
use crate::sql::{Binds, ci_run_id, get, one, required_one, rows};
use crate::trackers::RepoForge;

/// The JUnit duplicate identity: a CI retry whose response was lost uploads the
/// same bytes under the same attribution, so it must not queue a second Run.
///
/// A stored row matches when every column here is equal, with NULLs matching
/// NULLs for the attribution the upload did not send, and with a stored NULL
/// `line_base` read as 1. Two parallel identical uploads can both insert: there
/// is no unique constraint behind this, and the check is best effort.
const DUPLICATE_SQL: &str = "
    SELECT * FROM reports
     WHERE kind = $1
       AND project_id = $2
       AND commit_sha = $3
       AND ci_run_id = $4
       AND ci_run_attempt IS NOT DISTINCT FROM $5
       AND ci_job_id IS NOT DISTINCT FROM $6
       AND COALESCE(line_base, 1) = $7
       AND body_sha256 IS NOT DISTINCT FROM $8
     ORDER BY id DESC
     LIMIT 1
";

/// An un-added pending JUnit Report, carrying the raw XML and its digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewJunitReport {
    /// The Project the upload named, or the Repo's `default` Project.
    pub project_id: i32,
    /// The Repo the Project belongs to.
    pub repo_id: i32,
    /// The uploaded bytes.
    pub body: Vec<u8>,
    /// The commit the Report covers.
    pub commit_sha: String,
    /// The branch the commit is on; `main` when the upload named none.
    pub branch: String,
    /// The CI provider's run id, `""` when the upload named none.
    pub ci_run_id: String,
    /// The Project root the upload named, when it named one.
    pub root: Option<String>,
    /// The base the runner used for line numbers: `1` or `0`.
    pub line_base: Option<i32>,
    /// The CI provider's Job id, when the upload named one.
    pub ci_job_id: Option<String>,
    /// Which attempt of the CI run this is, when the upload named one.
    pub ci_run_attempt: Option<i32>,
    /// The Pipeline the Job belongs to, when the upload named one.
    pub pipeline: Option<String>,
    /// The Repo's Default branch, when the upload named one.
    pub default_branch: Option<String>,
    /// The upload trace's `traceparent`, when that trace was sampled.
    pub trace_context: Option<String>,
    /// The Forge the upload named, when it named one.
    pub upload_forge: Option<RepoForge>,
}

impl NewJunitReport {
    /// The SHA-256 digest of the uploaded bytes.
    ///
    /// The duplicate lookup and the stored row both read it from here, so they
    /// cannot disagree.
    #[must_use]
    pub fn body_sha256(&self) -> String {
        body_digest(&self.body)
    }

    /// The row to insert, pending and created at `now`.
    #[must_use]
    pub fn into_active_model(self, now: DateTimeWithTimeZone) -> reports::ActiveModel {
        let body_sha256 = self.body_sha256();
        reports::ActiveModel {
            kind: Set(ReportKind::Junit.as_str().to_owned()),
            project_id: Set(Some(self.project_id)),
            repo_id: Set(self.repo_id),
            body: Set(self.body),
            body_sha256: Set(Some(body_sha256)),
            commit_sha: Set(self.commit_sha),
            branch: Set(self.branch),
            ci_run_id: Set(self.ci_run_id),
            root: Set(self.root),
            line_base: Set(self.line_base),
            ci_job_id: Set(self.ci_job_id),
            ci_run_attempt: Set(self.ci_run_attempt),
            pipeline: Set(self.pipeline),
            default_branch: Set(self.default_branch),
            trace_context: Set(self.trace_context),
            status: Set(ReportStatus::Pending.as_str().to_owned()),
            created_at: Set(now),
            retry_count: Set(0),
            ..Default::default()
        }
    }
}

/// An un-added pending Pipeline Report: no Project (a Pipeline run is not tied
/// to one) and no body digest (only JUnit rows are duplicate-checked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPipelineReport {
    /// The Repo the Pipeline run belongs to.
    pub repo_id: i32,
    /// The stored body: the validated payload, canonically serialized.
    pub body: Vec<u8>,
    /// The commit the attempt ran.
    pub commit_sha: String,
    /// The branch the commit is on.
    pub branch: String,
    /// The CI provider's run id, `""` when the reporter sent none.
    pub ci_run_id: String,
    /// Which attempt of the CI run this is, numbered from 1.
    pub ci_run_attempt: i32,
    /// The Pipeline's name.
    pub pipeline: Option<String>,
    /// The Repo's Default branch, when the reporter knew it.
    pub default_branch: Option<String>,
    /// The upload trace's `traceparent`, when that trace was sampled.
    pub trace_context: Option<String>,
}

impl NewPipelineReport {
    /// The row to insert, pending and created at `now`.
    #[must_use]
    pub fn into_active_model(self, now: DateTimeWithTimeZone) -> reports::ActiveModel {
        reports::ActiveModel {
            kind: Set(ReportKind::Pipeline.as_str().to_owned()),
            project_id: Set(None),
            repo_id: Set(self.repo_id),
            body: Set(self.body),
            body_sha256: Set(None),
            commit_sha: Set(self.commit_sha),
            branch: Set(self.branch),
            ci_run_id: Set(self.ci_run_id),
            ci_run_attempt: Set(Some(self.ci_run_attempt)),
            pipeline: Set(self.pipeline),
            default_branch: Set(self.default_branch),
            trace_context: Set(self.trace_context),
            status: Set(ReportStatus::Pending.as_str().to_owned()),
            created_at: Set(now),
            retry_count: Set(0),
            ..Default::default()
        }
    }
}

/// A CI attempt number as the column holds it.
///
/// Both ingest routes refuse an attempt past `i32::MAX` with a 400 before one is
/// stored, so this saturates only for a payload an earlier build of this server
/// wrote before that rule existed: the column is what limits it, and failing that stored Report
/// would lose a Run over an attempt number nobody reads.
#[must_use]
pub fn stored_ci_run_attempt(ci_run_attempt: i64) -> i32 {
    i32::try_from(ci_run_attempt).unwrap_or(i32::MAX)
}

/// The stored JUnit Report with the same identity as `candidate`, newest first.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the lookup fails or a row cannot be read.
#[tracing::instrument(target = "flakeradar_otel", name = "find junit duplicate", skip_all, fields(db.operation.name = "find junit duplicate"))]
pub async fn find_junit_duplicate(
    db: &impl ConnectionTrait,
    candidate: &NewJunitReport,
) -> Result<Option<reports::Model>, DbError> {
    let optional_int = |value: Option<i32>| value.map_or(Value::Int(None), Value::from);
    let statement = Statement::from_sql_and_values(
        DbBackend::Postgres,
        DUPLICATE_SQL,
        [
            Value::from(ReportKind::Junit.as_str()),
            Value::from(candidate.project_id),
            Value::from(candidate.commit_sha.clone()),
            Value::from(candidate.ci_run_id.clone()),
            optional_int(candidate.ci_run_attempt),
            candidate
                .ci_job_id
                .clone()
                .map_or(Value::String(None), Value::from),
            optional_int(candidate.line_base),
            Value::from(candidate.body_sha256()),
        ],
    );
    match db.query_one_raw(statement).await? {
        Some(row) => Ok(Some(reports::Model::from_query_result(&row, "")?)),
        None => Ok(None),
    }
}

/// Writes the upload Forge on the Repo when it differs, and answers whether it changed.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
async fn store_upload_forge(
    transaction: &impl ConnectionTrait,
    repo_id: i32,
    upload_forge: Option<&RepoForge>,
) -> Result<bool, DbError> {
    let Some(forge) = upload_forge else {
        return Ok(false);
    };
    let done = transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE repos SET upload_forge_kind = $2, upload_forge_address = $3 \
             WHERE id = $1 \
               AND (upload_forge_kind IS DISTINCT FROM $2 \
                    OR upload_forge_address IS DISTINCT FROM $3)",
            [
                Value::from(repo_id),
                Value::from(forge.kind.as_str()),
                Value::from(forge.address.clone()),
            ],
        ))
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Stores a pending JUnit Report, or answers the one already stored, as one
/// unit of work.
///
/// `repo` and `project` are the normalized names the upload arrived with; the
/// Project they name is created with the Repo when either is missing. The
/// candidate carries its attribution and body, not its ids: this resolves them,
/// because the duplicate lookup reads the Project. A stored duplicate answers with
/// its id and status and commits nothing, rolling back the Repo and Project this
/// call created; a new Report is committed pending.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the transaction, a statement or the commit
/// fails, and [`DbError::UnknownReportStatus`] when a duplicate's stored status is
/// one this version does not write.
#[expect(
    clippy::too_many_arguments,
    reason = "the accept names the Access Scope, Caller, IP, repo, project and clock"
)]
#[tracing::instrument(target = "flakeradar_otel", name = "accept junit report", skip_all, fields(db.operation.name = "accept junit report"))]
pub async fn accept_junit_report(
    db: &(impl ConnectionTrait + TransactionTrait),
    access: &AccessScope,
    caller: &Caller,
    ip: Option<&str>,
    repo: &str,
    project: &str,
    candidate: NewJunitReport,
    now: DateTimeWithTimeZone,
) -> Result<IngestAccepted, DbError> {
    if !access.contains(repo) {
        let _ = audit::record(
            db,
            AuditRecord {
                caller,
                ip,
                action: "report.upload",
                repo: Some(repo),
                target: None,
                outcome: AuditOutcome::Denied,
                detail: None,
                at: now,
            },
        )
        .await;
        return Err(out_of_scope());
    }
    let transaction = db.begin().await?;
    let created = get_or_create_project(&transaction, repo, project, now).await?;
    let candidate = NewJunitReport {
        project_id: created.id,
        repo_id: created.repo_id,
        ..candidate
    };
    if let Some(existing) = find_junit_duplicate(&transaction, &candidate).await? {
        // A duplicate queues nothing, and the Repo and Project this call may have
        // created are not committed either.
        transaction.rollback().await?;
        let report_id = i64::from(existing.id);
        let audit_tx = db.begin().await?;
        audit::record(
            &audit_tx,
            AuditRecord {
                caller,
                ip,
                action: "report.upload",
                repo: Some(repo),
                target: Some(&report_id.to_string()),
                outcome: AuditOutcome::Ok,
                detail: None,
                at: now,
            },
        )
        .await?;
        audit_tx.commit().await?;
        return Ok(IngestAccepted {
            report_id,
            status: report_status(&existing.status)?,
            duplicate: true,
        });
    }
    let upload_forge = candidate.upload_forge.clone();
    let inserted = reports::Entity::insert(candidate.into_active_model(now))
        .exec_with_returning(&transaction)
        .await?;
    let report_id = i64::from(inserted.id);
    let upload_forge_changed =
        store_upload_forge(&transaction, inserted.repo_id, upload_forge.as_ref()).await?;
    let detail = match (&upload_forge, upload_forge_changed) {
        (Some(forge), true) => Some(serde_json::json!({
            "upload_forge": {"kind": forge.kind, "address": forge.address}
        })),
        _ => None,
    };
    audit::record(
        &transaction,
        AuditRecord {
            caller,
            ip,
            action: "report.upload",
            repo: Some(repo),
            target: Some(&report_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail,
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(IngestAccepted {
        report_id,
        status: ReportStatus::Pending,
        duplicate: false,
    })
}

/// Stores a pending Pipeline Report with its Repo, as one unit of work.
///
/// `repo` is the normalized name the payload arrived with, and the Repo is
/// created when the database has none; the report carries its attribution and
/// body, not its id. A Pipeline Report is never duplicate-checked, so every
/// accepted payload stores one new row.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the transaction, a statement or the commit
/// fails, which leaves neither the Repo nor the Report stored.
#[tracing::instrument(target = "flakeradar_otel", name = "accept pipeline report", skip_all, fields(db.operation.name = "accept pipeline report"))]
pub async fn accept_pipeline_report(
    db: &(impl ConnectionTrait + TransactionTrait),
    access: &AccessScope,
    caller: &Caller,
    ip: Option<&str>,
    repo: &str,
    report: NewPipelineReport,
    now: DateTimeWithTimeZone,
) -> Result<IngestAccepted, DbError> {
    if !access.contains(repo) {
        let _ = audit::record(
            db,
            AuditRecord {
                caller,
                ip,
                action: "report.upload",
                repo: Some(repo),
                target: None,
                outcome: AuditOutcome::Denied,
                detail: None,
                at: now,
            },
        )
        .await;
        return Err(out_of_scope());
    }
    let transaction = db.begin().await?;
    let created = get_or_create_repo(&transaction, repo, now).await?;
    let report = NewPipelineReport {
        repo_id: created.id,
        ..report
    };
    let inserted = reports::Entity::insert(report.into_active_model(now))
        .exec_with_returning(&transaction)
        .await?;
    let report_id = i64::from(inserted.id);
    audit::record(
        &transaction,
        AuditRecord {
            caller,
            ip,
            action: "report.upload",
            repo: Some(repo),
            target: Some(&report_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: None,
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(IngestAccepted {
        report_id,
        status: ReportStatus::Pending,
        duplicate: false,
    })
}

/// The refusal an upload outside the Caller's Scope answers with.
fn out_of_scope() -> DbError {
    DbError::OutOfScope {
        detail: "This credential does not cover that Repo.".to_owned(),
    }
}

/// The stored body of a JUnit Report and the `line_base` it was parsed with.
///
/// A stored NULL `line_base` predates the parameter and reads as 1.
#[must_use]
pub fn stored_junit_body(report: &reports::Model) -> (&[u8], i32) {
    (&report.body, report.line_base.unwrap_or(1))
}

/// The stored body of a Pipeline Report read back as its payload: the inverse of
/// [`flakeradar_core::dto::pipeline_body`].
///
/// # Errors
///
/// Returns [`DbError::StoredReportBody`] when the stored body is not a valid
/// Pipeline payload, which means the row was not written by this server.
pub fn stored_pipeline_report(report: &reports::Model) -> Result<PipelineReportIn, DbError> {
    serde_json::from_slice(&report.body).map_err(|error| DbError::StoredReportBody {
        detail: error.to_string(),
    })
}

/// The complete transition: processed, with its counts, its Run link and no
/// error. Field-only; the caller owns the transaction.
pub fn complete_report(
    report: &mut reports::Model,
    now: DateTimeWithTimeZone,
    run_id: Option<i32>,
    counts: JsonValue,
) {
    ReportStatus::Processed
        .as_str()
        .clone_into(&mut report.status);
    report.counts = Some(counts);
    report.run_id = run_id;
    report.error = None;
    report.processed_at = Some(now);
}

/// The permanent-failure transition. A permanent failure spends no retry budget,
/// so `retry_count` is untouched. Field-only; the caller owns the transaction.
pub fn fail_report(report: &mut reports::Model, now: DateTimeWithTimeZone, error: &str) {
    ReportStatus::Failed.as_str().clone_into(&mut report.status);
    report.error = Some(error.to_owned());
    report.processed_at = Some(now);
}

/// The requeue transition: spend one automatic retry and put the Report back in
/// the queue. Only the transient path uses it. Field-only; the caller owns the
/// transaction.
pub fn requeue_report(report: &mut reports::Model, error: Option<&str>) {
    report.retry_count += 1;
    ReportStatus::Pending
        .as_str()
        .clone_into(&mut report.status);
    report.error = error.map(str::to_owned);
    report.processed_at = None;
}

/// The manual-retry transition: a human puts a failed Report back in the queue
/// with a fresh automatic-retry budget. Field-only; the caller owns the
/// transaction.
pub fn reset_for_retry(report: &mut reports::Model) {
    report.retry_count = 0;
    ReportStatus::Pending
        .as_str()
        .clone_into(&mut report.status);
    report.error = None;
    report.processed_at = None;
}

/// Writes a Report that a transition changed, keeping every other column.
///
/// SeaORM 2 turns a `Model` into an `ActiveModel` of `Unchanged` values, so an
/// `UPDATE` built from a mutated model sends no column at all and silently
/// leaves the row alone. `reset_all` promotes the read values back to `Set`.
#[tracing::instrument(target = "flakeradar_otel", name = "write report", skip_all, fields(db.operation.name = "write report"))]
pub(crate) async fn write_report(
    report: &reports::Model,
    db: &impl ConnectionTrait,
) -> Result<(), DbError> {
    report
        .clone()
        .into_active_model()
        .reset_all()
        .update(db)
        .await?;
    Ok(())
}

/// The columns one queue row serves, with the names the response spells them by.
///
/// `repo_name` is always there, because `repo_id` is NOT NULL; `project_name` is
/// `NULL` for a Pipeline Report.
const QUEUE_SELECT: &str = "
    SELECT reports.id, reports.kind, repos.name AS repo_name,
           projects.name AS project_name, reports.commit_sha, reports.branch,
           reports.ci_run_id, reports.status, reports.error, reports.counts,
           reports.run_id, reports.retry_count, reports.created_at,
           reports.processed_at
      FROM reports
      JOIN repos ON reports.repo_id = repos.id
      LEFT JOIN projects ON reports.project_id = projects.id
";

/// One stored Report with the names the response spells it by.
#[derive(Debug)]
pub struct StoredReport {
    /// The row itself.
    pub report: reports::Model,
    /// The Repo's `owner/name` or `group/subgroup/name`.
    pub repo: String,
    /// The Project's name, or `None` for a Pipeline Report.
    pub project: Option<String>,
}

impl StoredReport {
    /// The Report as the API serves it.
    ///
    /// # Errors
    ///
    /// Returns [`DbError::UnknownReportStatus`] when the row holds a status this
    /// version does not write, which means the row was not written by this server.
    pub fn into_out(self) -> Result<ReportOut, DbError> {
        Ok(ReportOut {
            id: i64::from(self.report.id),
            kind: report_kind(&self.report.kind)?,
            repo: self.repo,
            project: self.project,
            commit_sha: self.report.commit_sha,
            branch: self.report.branch,
            ci_run_id: ci_run_id(&self.report.ci_run_id, "ci_run_id")?,
            status: report_status(&self.report.status)?,
            error: self.report.error,
            counts: self.report.counts,
            run_id: self.report.run_id.map(i64::from),
            retry_count: i64::from(self.report.retry_count),
            created_at: self.report.created_at.with_timezone(&Utc),
            processed_at: self.report.processed_at.map(|at| at.with_timezone(&Utc)),
        })
    }
}

/// The stored Report `report_id` names, regardless of the Access Scope.
async fn stored_report_unscoped(
    db: &impl ConnectionTrait,
    report_id: i64,
) -> Result<Option<StoredReport>, DbError> {
    let sql = "SELECT reports.*, repos.name AS repo_name, projects.name AS project_name \
           FROM reports \
           JOIN repos ON reports.repo_id = repos.id \
           LEFT JOIN projects ON reports.project_id = projects.id \
          WHERE reports.id = $1";
    let Some(row) = one(db, sql, vec![Value::from(report_id)]).await? else {
        return Ok(None);
    };
    let repo: String = get(&row, "repo_name")?;
    Ok(Some(StoredReport {
        report: reports::Model::from_query_result(&row, "")?,
        repo,
        project: get(&row, "project_name")?,
    }))
}

/// Reads the stored Failed Report `report_id` names and locks its row.
///
/// The status filter runs before PostgreSQL locks a row, so a pending or
/// processed Report is not locked. A waiter that loses a race rechecks the
/// committed row and gets no row when the winner changed its status.
async fn locked_failed_report_unscoped(
    db: &impl ConnectionTrait,
    report_id: i64,
) -> Result<Option<StoredReport>, DbError> {
    let sql = "SELECT reports.*, repos.name AS repo_name, projects.name AS project_name \
           FROM reports \
           JOIN repos ON reports.repo_id = repos.id \
           LEFT JOIN projects ON reports.project_id = projects.id \
          WHERE reports.id = $1 AND reports.status = $2 \
            FOR UPDATE OF reports";
    let Some(row) = one(
        db,
        sql,
        vec![
            Value::from(report_id),
            Value::from(ReportStatus::Failed.as_str()),
        ],
    )
    .await?
    else {
        return Ok(None);
    };
    let repo: String = get(&row, "repo_name")?;
    Ok(Some(StoredReport {
        report: reports::Model::from_query_result(&row, "")?,
        repo,
        project: get(&row, "project_name")?,
    }))
}

/// The stored Report `report_id` names, with its Repo and Project names.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails or a row cannot be read.
#[tracing::instrument(target = "flakeradar_otel", name = "read report", skip_all, fields(db.operation.name = "read report"))]
pub async fn stored_report(
    db: &impl ConnectionTrait,
    access: &AccessScope,
    report_id: i64,
) -> Result<Option<StoredReport>, DbError> {
    Ok(stored_report_unscoped(db, report_id)
        .await?
        .filter(|stored| access.contains(&stored.repo)))
}

/// How the Failed guard found the Report a write was asked to change.
///
/// Both manual writes accept one Report and refuse the rest, and the route maps
/// the two refusals to different statuses, so the guard names them apart.
enum FailedGuard {
    /// No Report has this id.
    NotFound,
    /// The Report exists, but its Repo is outside the Caller's Scope.
    OutOfScope,
    /// The Report exists and holds some other status.
    NotFailed,
    /// The Report, loaded and Failed.
    Failed(Box<StoredReport>),
}

/// Loads the Report `report_id` names and refuses what no manual write accepts:
/// every status but Failed. This is the whole Failed guard; a caller who answers
/// a refusal maps it to its own enum.
///
/// Only a Failed row is locked `FOR UPDATE`, so two manual writes on one Report
/// cannot overlap and the second sees the first's commit, while a write on a
/// Report under processing returns at once. When the locking read returns no
/// row, an unlocked read separates `NotFound` and `OutOfScope` from `NotFailed`.
async fn load_failed(
    db: &impl ConnectionTrait,
    access: &AccessScope,
    report_id: i64,
) -> Result<FailedGuard, DbError> {
    if let Some(stored) = locked_failed_report_unscoped(db, report_id).await? {
        return Ok(if access.contains(&stored.repo) {
            FailedGuard::Failed(Box::new(stored))
        } else {
            FailedGuard::OutOfScope
        });
    }
    Ok(match stored_report_unscoped(db, report_id).await? {
        None => FailedGuard::NotFound,
        Some(stored) if !access.contains(&stored.repo) => FailedGuard::OutOfScope,
        Some(_) => FailedGuard::NotFailed,
    })
}

/// What a manual retry found.
#[derive(Debug)]
pub enum RetryAnswer {
    /// No Report has this id.
    NotFound,
    /// The Report exists but did not fail, so a person may not retry it.
    NotFailed,
    /// The Report is back in the queue, with the names the response spells.
    Retried(Box<StoredReport>),
}

/// What a dismiss found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissAnswer {
    /// No Report has this id.
    NotFound,
    /// The Report exists but did not fail, so a person may not dismiss it.
    NotFailed,
    /// The Report is gone.
    Dismissed,
}

/// Puts a failed Report back in the queue: loads it, refuses what is not Failed,
/// applies [`reset_for_retry`] and writes the row.
///
/// The write is the whole row as it was just loaded with the transition applied,
/// through the same helper the processor uses, so the transition's field set is
/// stated once. The load and the one `UPDATE` need no transaction of their own:
/// a single statement is atomic, and nothing else the call does is persisted.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the load or the write fails.
#[tracing::instrument(target = "flakeradar_otel", name = "retry failed report", skip_all, fields(db.operation.name = "retry failed report"))]
pub async fn retry_failed_report(
    db: &(impl ConnectionTrait + TransactionTrait),
    access: &AccessScope,
    caller: &Caller,
    ip: Option<&str>,
    report_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<RetryAnswer, DbError> {
    let transaction = db.begin().await?;
    let mut stored = match load_failed(&transaction, access, report_id).await? {
        FailedGuard::NotFound | FailedGuard::OutOfScope => {
            transaction.rollback().await?;
            return Ok(RetryAnswer::NotFound);
        }
        FailedGuard::NotFailed => {
            transaction.rollback().await?;
            return Ok(RetryAnswer::NotFailed);
        }
        FailedGuard::Failed(stored) => stored,
    };
    reset_for_retry(&mut stored.report);
    write_report(&stored.report, &transaction).await?;
    audit::record(
        &transaction,
        AuditRecord {
            caller,
            ip,
            action: "report.retry",
            repo: Some(&stored.repo),
            target: Some(&report_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: None,
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(RetryAnswer::Retried(stored))
}

/// Deletes a failed Report: loads it, refuses what is not Failed and removes the
/// row.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the load or the delete fails.
#[tracing::instrument(target = "flakeradar_otel", name = "dismiss failed report", skip_all, fields(db.operation.name = "dismiss failed report"))]
pub async fn dismiss_failed_report(
    db: &(impl ConnectionTrait + TransactionTrait),
    access: &AccessScope,
    caller: &Caller,
    ip: Option<&str>,
    report_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<DismissAnswer, DbError> {
    let transaction = db.begin().await?;
    let (id, repo) = match load_failed(&transaction, access, report_id).await? {
        FailedGuard::NotFound | FailedGuard::OutOfScope => {
            transaction.rollback().await?;
            return Ok(DismissAnswer::NotFound);
        }
        FailedGuard::NotFailed => {
            transaction.rollback().await?;
            return Ok(DismissAnswer::NotFailed);
        }
        FailedGuard::Failed(stored) => (stored.report.id, stored.repo),
    };
    reports::Entity::delete_by_id(id).exec(&transaction).await?;
    audit::record(
        &transaction,
        AuditRecord {
            caller,
            ip,
            action: "report.delete",
            repo: Some(&repo),
            target: Some(&report_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: None,
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(DismissAnswer::Dismissed)
}

/// How many Reports are pending and how many failed.
///
/// A database that holds no Report of a status counts zero rather than leaving
/// the status out, which is what one filtered `count(*)` per status gives.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "report summary", skip_all, fields(db.operation.name = "report summary"))]
pub async fn report_summary(
    db: &impl ConnectionTrait,
    access: &AccessScope,
) -> Result<ReportSummaryOut, DbError> {
    let mut binds = Binds::new();
    let pending = binds.bind(Value::from(ReportStatus::Pending.as_str()));
    let failed = binds.bind(Value::from(ReportStatus::Failed.as_str()));
    apply_access(access, "repos.name", &mut binds);
    let sql = format!(
        "SELECT count(*) FILTER (WHERE reports.status = {pending}) AS pending, \
                count(*) FILTER (WHERE reports.status = {failed}) AS failed \
           FROM reports JOIN repos ON reports.repo_id = repos.id{}",
        binds.suffix()
    );
    let row = required_one(db, sql, binds.into_values(), "report summary").await?;
    Ok(ReportSummaryOut {
        pending: get(&row, "pending")?,
        failed: get(&row, "failed")?,
    })
}

/// The queue, newest first, optionally only one status.
///
/// `limit` is the route's own bound; the caller validates it.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails or a row cannot be read.
#[tracing::instrument(target = "flakeradar_otel", name = "list reports", skip_all, fields(db.operation.name = "list reports"))]
pub async fn list_reports(
    db: &impl ConnectionTrait,
    access: &AccessScope,
    status: Option<&str>,
    limit: i64,
) -> Result<Vec<ReportOut>, DbError> {
    let mut sql = QUEUE_SELECT.to_owned();
    let mut binds = Binds::new();
    apply_access(access, "repos.name", &mut binds);
    if let Some(status) = status {
        binds.eq("reports.status", Value::from(status));
    }
    let limit = binds.bind(Value::from(limit));
    sql.push_str(&binds.suffix());
    sql.push_str(" ORDER BY reports.id DESC LIMIT ");
    sql.push_str(&limit);
    let mut out = Vec::new();
    for row in rows(db, sql, binds.into_values()).await? {
        out.push(report_out(&row)?);
    }
    Ok(out)
}

/// The kind one stored spelling names, refusing what this version never writes.
///
/// # Errors
///
/// Returns [`DbError::UnknownReportKind`] for a spelling the two [`ReportKind`]
/// variants do not cover.
pub fn report_kind(text: &str) -> Result<ReportKind, DbError> {
    ReportKind::from_wire(text).ok_or_else(|| DbError::UnknownReportKind {
        value: text.to_owned(),
    })
}

/// The status one stored spelling names, refusing what this version never writes.
///
/// # Errors
///
/// Returns [`DbError::UnknownReportStatus`] for a spelling the three
/// [`ReportStatus`] variants do not cover.
pub fn report_status(text: &str) -> Result<ReportStatus, DbError> {
    ReportStatus::from_wire(text).ok_or_else(|| DbError::UnknownReportStatus {
        value: text.to_owned(),
    })
}

/// One Report of the list, from its row.
fn report_out(row: &sea_orm::QueryResult) -> Result<ReportOut, DbError> {
    let created_at: DateTimeWithTimeZone = get(row, "created_at")?;
    let processed_at: Option<DateTimeWithTimeZone> = get(row, "processed_at")?;
    Ok(ReportOut {
        id: i64::from(get::<i32>(row, "id")?),
        kind: report_kind(&get::<String>(row, "kind")?)?,
        repo: get(row, "repo_name")?,
        project: get(row, "project_name")?,
        commit_sha: get(row, "commit_sha")?,
        branch: get(row, "branch")?,
        ci_run_id: ci_run_id(&get::<String>(row, "ci_run_id")?, "ci_run_id")?,
        status: report_status(&get::<String>(row, "status")?)?,
        error: get(row, "error")?,
        counts: get(row, "counts")?,
        run_id: get::<Option<i32>>(row, "run_id")?.map(i64::from),
        retry_count: i64::from(get::<i32>(row, "retry_count")?),
        created_at: created_at.with_timezone(&Utc),
        processed_at: processed_at.map(|at| at.with_timezone(&Utc)),
    })
}
