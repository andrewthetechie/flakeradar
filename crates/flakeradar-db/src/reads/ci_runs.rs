//! The CI-run listings the routes and the MCP tools serve: the failing Tests and
//! failed Jobs of one CI run attempt, with its known attempts and its Report
//! counts. The listing reads the failing (Test, Run) pairs first and then the
//! Executions behind them, so one attempt of a busy Repo answers in a few
//! statements instead of one per pair.

// Rust guideline compliant 2026-07-21

use std::collections::{BTreeMap, BTreeSet};

use flakeradar_core::{
    classify::FailureCategory, dto::CiRunFailedJobOut, dto::CiRunFailuresOut,
    dto::CiRunTestFailureOut, dto::ReportCountsOut, helpers::job_issue_url, helpers::job_url,
    helpers::tier_for, model::ExecutionStatus, model::FailedJobOutcome, model::ReportStatus,
    types::CiRunId,
};
use sea_orm::{ConnectionTrait, QueryResult, Value};

use crate::attribution::{explained_ci_job_ids, int_array};
use crate::entity::{stored_category, test_flags};
use crate::error::DbError;
use crate::sql::{execution_status, get, id, one, optional_timestamp, required_one, rows, score};

use super::{CI_RUN_MESSAGE_MAX, ReadError, ReadSettings, Scope};

/// One execution of a failing (Test, Run) pair, as the CI run listing reads it.
#[derive(Debug, Clone)]
struct PairExecution {
    status: ExecutionStatus,
    failure_category: Option<FailureCategory>,
    message: String,
}

/// The failing Tests and failed Jobs of one CI run attempt.
///
/// The CI run belongs to its Repo through its reports, so the scope contributes
/// its Repo name and ignores any Project it names. A scope that names no Repo
/// answers what an unknown one does.
///
/// `ci_run_attempt = None` means the highest known attempt.
///
/// # Errors
///
/// Returns [`ReadError::NotFound`] for an unknown Repo, CI run or attempt, and
/// [`ReadError::Database`] when a statement fails.
pub async fn ci_run_failures(
    db: &impl ConnectionTrait,
    scope: &Scope,
    ci_run_id: &CiRunId,
    ci_run_attempt: Option<i64>,
    settings: &ReadSettings,
    limit: i64,
) -> Result<CiRunFailuresOut, ReadError> {
    let Some(name) = scope.repo() else {
        return Err(ReadError::NotFound("Repo not found".to_owned()));
    };
    if !scope.access().contains(name) {
        return Err(ReadError::NotFound("Repo not found".to_owned()));
    }
    let Some(repo_row) = one(
        db,
        "SELECT id, name FROM repos WHERE name = $1".to_owned(),
        vec![Value::from(name)],
    )
    .await?
    else {
        return Err(ReadError::NotFound("Repo not found".to_owned()));
    };
    let repo_id: i32 = get(&repo_row, "id")?;
    let repo_name: String = get(&repo_row, "name")?;
    let attempts = ci_run_attempts(db, repo_id, ci_run_id).await?;
    if attempts.is_empty() {
        return Err(ReadError::NotFound("CI run not found".to_owned()));
    }
    let attempt = match ci_run_attempt {
        None => attempts.iter().next_back().copied().unwrap_or(1),
        Some(attempt) => {
            let wanted = i32::try_from(attempt).unwrap_or(i32::MAX);
            if !attempts.contains(&wanted) {
                return Err(ReadError::NotFound("CI run attempt not found".to_owned()));
            }
            wanted
        }
    };
    let (failures, total) =
        ci_run_test_failures(db, repo_id, &repo_name, ci_run_id, attempt, settings, limit).await?;
    let failed_jobs = ci_run_failed_jobs(db, repo_id, &repo_name, ci_run_id, attempt).await?;
    Ok(CiRunFailuresOut {
        repo: repo_name,
        ci_run_id: ci_run_id.clone(),
        ci_run_attempt: i64::from(attempt),
        flake_threshold: settings.flake_threshold,
        reports: ci_run_report_counts(db, repo_id, ci_run_id, attempt).await?,
        total_failures: total,
        truncated: total > i64::try_from(failures.len()).unwrap_or(i64::MAX),
        failures,
        failed_jobs,
    })
}

/// Every known attempt of one CI run in one Repo (NULL counts as 1).
async fn ci_run_attempts(
    db: &impl ConnectionTrait,
    repo_id: i32,
    ci_run_id: &CiRunId,
) -> Result<BTreeSet<i32>, DbError> {
    let mut attempts = BTreeSet::new();
    let statements = [
        "SELECT DISTINCT coalesce(ci_run_attempt, 1) AS attempt FROM reports \
          WHERE repo_id = $1 AND ci_run_id = $2",
        "SELECT DISTINCT coalesce(tr.ci_run_attempt, 1) AS attempt \
           FROM test_runs tr JOIN projects p ON p.id = tr.project_id \
          WHERE p.repo_id = $1 AND tr.ci_run_id = $2",
        "SELECT DISTINCT e.ci_run_attempt AS attempt \
           FROM job_executions e \
           JOIN jobs j ON j.id = e.job_id \
           JOIN pipelines p ON p.id = j.pipeline_id \
          WHERE p.repo_id = $1 AND e.ci_run_id = $2",
    ];
    for sql in statements {
        for row in rows(
            db,
            sql,
            vec![
                Value::from(repo_id),
                Value::from(ci_run_id.as_str().to_owned()),
            ],
        )
        .await?
        {
            let _ = attempts.insert(get::<i32>(&row, "attempt")?);
        }
    }
    Ok(attempts)
}

/// Counts of both Report kinds for one Repo and CI run attempt.
async fn ci_run_report_counts(
    db: &impl ConnectionTrait,
    repo_id: i32,
    ci_run_id: &CiRunId,
    attempt: i32,
) -> Result<ReportCountsOut, DbError> {
    let sql = "SELECT status, count(*) AS count FROM reports \
                WHERE repo_id = $1 AND ci_run_id = $2 AND coalesce(ci_run_attempt, 1) = $3 \
                GROUP BY status";
    let mut counts = ReportCountsOut {
        pending: 0,
        processed: 0,
        failed: 0,
    };
    for row in rows(
        db,
        sql,
        vec![
            Value::from(repo_id),
            Value::from(ci_run_id.as_str().to_owned()),
            Value::from(attempt),
        ],
    )
    .await?
    {
        let status: String = get(&row, "status")?;
        let count: i64 = get(&row, "count")?;
        match ReportStatus::from_wire(&status) {
            Some(ReportStatus::Pending) => counts.pending = count,
            Some(ReportStatus::Processed) => counts.processed = count,
            Some(ReportStatus::Failed) => counts.failed = count,
            None => {}
        }
    }
    Ok(counts)
}

/// The failing (Test, Run) pairs of one CI run attempt, capped at `limit`.
async fn ci_run_test_failures(
    db: &impl ConnectionTrait,
    repo_id: i32,
    repo_name: &str,
    ci_run_id: &CiRunId,
    attempt: i32,
    settings: &ReadSettings,
    limit: i64,
) -> Result<(Vec<CiRunTestFailureOut>, i64), DbError> {
    let mut values = vec![
        Value::from(repo_id),
        Value::from(ci_run_id.as_str().to_owned()),
        Value::from(attempt),
    ];
    let total_sql = "SELECT count(*) AS total FROM ( \
         SELECT e.test_case_id, e.test_run_id \
           FROM test_executions e \
           JOIN test_runs tr ON tr.id = e.test_run_id \
           JOIN projects p ON p.id = tr.project_id \
          WHERE p.repo_id = $1 AND tr.ci_run_id = $2 \
            AND coalesce(tr.ci_run_attempt, 1) = $3 \
            AND e.status IN ('failed', 'error') \
          GROUP BY e.test_case_id, e.test_run_id) AS pairs";
    let count = required_one(db, total_sql, values.clone(), "CI run failure count").await?;
    let total: i64 = get(&count, "total")?;
    if total == 0 {
        return Ok((Vec::new(), 0));
    }
    values.push(Value::from(limit));
    let page_sql = "SELECT t.*, t.id AS test_id, p.name AS project_name, \
            tr.id AS run_id, tr.ci_job_id AS ci_job_id, tr.infra_suspect AS infra_suspect \
       FROM ( \
         SELECT e.test_case_id, e.test_run_id \
           FROM test_executions e \
           JOIN test_runs tr ON tr.id = e.test_run_id \
           JOIN projects p ON p.id = tr.project_id \
          WHERE p.repo_id = $1 AND tr.ci_run_id = $2 \
            AND coalesce(tr.ci_run_attempt, 1) = $3 \
            AND e.status IN ('failed', 'error') \
          GROUP BY e.test_case_id, e.test_run_id) AS pairs \
       JOIN test_cases t ON t.id = pairs.test_case_id \
       JOIN test_runs tr ON tr.id = pairs.test_run_id \
       JOIN projects p ON p.id = t.project_id \
      ORDER BY p.name, t.suite, t.classname, t.name, tr.id \
      LIMIT $4";
    let page = rows(db, page_sql, values).await?;
    let run_ids: Vec<i32> = page
        .iter()
        .map(|row| get::<i32>(row, "run_id"))
        .collect::<Result<_, _>>()?;
    let test_ids: Vec<i32> = page
        .iter()
        .map(|row| get::<i32>(row, "test_id"))
        .collect::<Result<_, _>>()?;
    let by_pair = pair_executions(db, vec![int_array(&run_ids), int_array(&test_ids)]).await?;
    let mut failures = Vec::with_capacity(page.len());
    for row in &page {
        if let Some(failure) = ci_run_failure_item(row, repo_name, &by_pair, settings)? {
            failures.push(failure);
        }
    }
    Ok((failures, total))
}

/// The Executions of each failing (Test, Run) pair, ordered by attempt then id.
async fn pair_executions(
    db: &impl ConnectionTrait,
    values: Vec<Value>,
) -> Result<BTreeMap<(i32, i32), Vec<PairExecution>>, DbError> {
    let exec_sql = "SELECT e.test_case_id, e.test_run_id, e.status, \
            e.failure_category, e.message \
       FROM test_executions e \
      WHERE e.test_run_id = ANY($1::INTEGER[]) \
        AND e.test_case_id = ANY($2::INTEGER[]) \
      ORDER BY e.attempt, e.id";
    let mut by_pair: BTreeMap<(i32, i32), Vec<PairExecution>> = BTreeMap::new();
    for row in rows(db, exec_sql, values).await? {
        let key = (
            get::<i32>(&row, "test_case_id")?,
            get::<i32>(&row, "test_run_id")?,
        );
        by_pair.entry(key).or_default().push(PairExecution {
            status: execution_status(&get::<String>(&row, "status")?)?,
            failure_category: stored_category(
                get::<Option<String>>(&row, "failure_category")?.as_deref(),
            ),
            message: get(&row, "message")?,
        });
    }
    Ok(by_pair)
}

/// One failing pair as the listing serializes it.
fn ci_run_failure_item(
    row: &QueryResult,
    repo_name: &str,
    by_pair: &BTreeMap<(i32, i32), Vec<PairExecution>>,
    settings: &ReadSettings,
) -> Result<Option<CiRunTestFailureOut>, DbError> {
    let test_id: i32 = get(row, "test_id")?;
    let run_id: i32 = get(row, "run_id")?;
    // The listing reads the pair's Executions; borrowing them keeps a 16 KB
    // Failure detail list where the map already holds it.
    let Some(executions) = by_pair.get(&(test_id, run_id)) else {
        return Ok(None);
    };
    let Some(last) = executions.last() else {
        // The pair was failing when it was counted, so it has at least one
        // Execution; a row deleted between the two reads is left out.
        return Ok(None);
    };
    let failing: Vec<&PairExecution> = executions
        .iter()
        .filter(|execution| execution.status.is_failing())
        .collect();
    let Some(last_failing) = failing.last() else {
        return Ok(None);
    };
    // The row comes from the pair query, which has no `repo_name` column, so the
    // caller's Repo name is what the issue url needs.
    let flags = test_flags(row, repo_name, settings)?;
    Ok(Some(CiRunTestFailureOut {
        test_id: id(test_id),
        project: get(row, "project_name")?,
        suite: get(row, "suite")?,
        classname: get(row, "classname")?,
        name: get(row, "name")?,
        run_id: id(run_id),
        ci_job_id: get(row, "ci_job_id")?,
        infra_suspect: get(row, "infra_suspect")?,
        status: last.status,
        failed_attempts: i64::try_from(failing.len()).unwrap_or(i64::MAX),
        failure_category: last_failing.failure_category,
        message: last_failing
            .message
            .chars()
            .take(CI_RUN_MESSAGE_MAX)
            .collect(),
        tier: flags.tier,
        flakiness_score: flags.score,
        confirmed_flake_count: i64::from(get::<i32>(row, "confirmed_flake_count")?),
        clean_streak: i64::from(get::<i32>(row, "clean_streak")?),
        fail_streak: flags.fail_streak,
        broken: flags.broken,
        quarantined: get(row, "quarantined")?,
        github_issue_number: flags.github_issue_number,
        github_issue_url: flags.github_issue_url,
        github_issue_closed: get(row, "github_issue_closed")?,
        new: flags.new,
    }))
}

/// The failed Job executions of one CI run attempt, each explained or unexplained.
async fn ci_run_failed_jobs(
    db: &impl ConnectionTrait,
    repo_id: i32,
    repo_name: &str,
    ci_run_id: &CiRunId,
    attempt: i32,
) -> Result<Vec<CiRunFailedJobOut>, DbError> {
    let sql = "SELECT e.ci_job_id AS ci_job_id, e.url AS url, j.id AS job_id, \
            j.name AS job_name, j.summary AS summary, j.flakiness_score AS flakiness_score, \
            j.flaky_since AS flaky_since, \
            j.confirmed_flake_count AS confirmed_flake_count, j.clean_streak AS clean_streak, \
            j.github_issue_number AS github_issue_number, \
            j.github_issue_closed AS github_issue_closed, \
            p.name AS pipeline_name, p.provider AS provider \
       FROM job_executions e \
       JOIN jobs j ON j.id = e.job_id \
       JOIN pipelines p ON p.id = j.pipeline_id \
      WHERE p.repo_id = $1 AND e.ci_run_id = $2 AND e.ci_run_attempt = $3 \
        AND e.status = 'failed' \
      ORDER BY p.name, j.name, e.id";
    let found = rows(
        db,
        sql,
        vec![
            Value::from(repo_id),
            Value::from(ci_run_id.as_str().to_owned()),
            Value::from(attempt),
        ],
    )
    .await?;
    let ci_job_ids: Vec<String> = found
        .iter()
        .map(|row| get::<String>(row, "ci_job_id"))
        .collect::<Result<_, _>>()?;
    let explained = explained_ci_job_ids(db, repo_id, &ci_job_ids).await?;
    let mut failed = Vec::with_capacity(found.len());
    for row in &found {
        let ci_job_id: String = get(row, "ci_job_id")?;
        let score = score(get(row, "flakiness_score")?, "flakiness_score")?;
        let flaky = optional_timestamp(row, "flaky_since")?.is_some();
        let provider: String = get(row, "provider")?;
        let issue_number: Option<i32> = get(row, "github_issue_number")?;
        let issue_number = issue_number.map(id);
        failed.push(CiRunFailedJobOut {
            job_id: id(get(row, "job_id")?),
            pipeline: get(row, "pipeline_name")?,
            name: get(row, "job_name")?,
            outcome: if explained.contains(&ci_job_id) {
                FailedJobOutcome::Explained
            } else {
                FailedJobOutcome::Unexplained
            },
            ci_job_id,
            url: job_url(&get::<String>(row, "url")?),
            summary: get(row, "summary")?,
            tier: tier_for(score, flaky),
            flakiness_score: score,
            confirmed_flake_count: i64::from(get::<i32>(row, "confirmed_flake_count")?),
            clean_streak: i64::from(get::<i32>(row, "clean_streak")?),
            github_issue_number: issue_number,
            github_issue_url: job_issue_url(repo_name, &provider, issue_number),
            github_issue_closed: get(row, "github_issue_closed")?,
        });
    }
    Ok(failed)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use flakeradar_core::model::ExecutionStatus;
    use flakeradar_test_support::TestDb;
    use sea_orm::{ConnectionTrait as _, DbBackend, Statement};

    use super::{PairExecution, ci_run_failure_item};
    use crate::reads::ReadSettings;

    /// The pair's rows can change between the two reads, which only a delete or
    /// a rewrite by another writer does.
    #[tokio::test]
    async fn a_pair_that_lost_its_failing_executions_is_left_out() {
        let db = TestDb::new().await.expect("a test database");
        let row = db
            .connection()
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT 1 AS test_id, 2 AS run_id",
            ))
            .await
            .expect("the query runs")
            .expect("one row");
        let passed = PairExecution {
            status: ExecutionStatus::Passed,
            failure_category: None,
            message: String::new(),
        };
        for executions in [None, Some(Vec::new()), Some(vec![passed])] {
            let by_pair: BTreeMap<_, _> = executions
                .into_iter()
                .map(|found| ((1, 2), found))
                .collect();
            let item = ci_run_failure_item(&row, "acme/app", &by_pair, &ReadSettings::default())
                .expect("the row reads");
            assert!(item.is_none(), "{by_pair:?}");
        }
    }
}
