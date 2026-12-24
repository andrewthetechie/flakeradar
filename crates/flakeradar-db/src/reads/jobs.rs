//! The Job reads the routes and the MCP tools serve: one Job's detail page with
//! its executions, explaining failures and runner groups, the runner statistics
//! behind them, the Jobs dashboard tile counts, and the substring search and
//! exact-name lookup over the Job entity. The grouping is stated once, as pure
//! functions over rows, so a runner's ranking can be read without a database.

// Rust guideline compliant 2026-07-21

use std::collections::{BTreeMap, BTreeSet};

use flakeradar_core::{
    dto::ExplainingTestOut, dto::JobExecutionOut, dto::JobHistoryOut, dto::JobOut,
    dto::JobSummaryOut, dto::RunnerStatOut, helpers::job_url, helpers::trend_for,
    model::EntityKind, model::JobOutcome, model::JobStatus, types::CiRunAttempt,
};
use sea_orm::{ConnectionTrait, QueryResult, Value};
use serde_json::Value as JsonValue;

use crate::attribution::{
    explained_ci_job_ids, int_array, job_execution_explained_sql, job_window_ids_overall_sql,
    summary_explaining_siblings,
};
use crate::entity::{entity, impact_since, job_out, row_prefix};
use crate::error::DbError;
use crate::score_history;
use crate::sql::{
    Binds, ci_run_id, execution_status, get, id, one, optional_timestamp, placeholder_list, rows,
    score, timestamp,
};

use super::board::{RunnerCounts, headline_counts, new_flaky_count, read_items, window_sums};
use super::test_cases::{find_ids, search};
use super::{
    EXPLAINED_TESTS_MAX, RUNNER_STATS_LIMIT, ReadSettings, Scope, apply_access, apply_scope,
    score_point,
};

/// One Job's detail page.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "get job", skip_all, fields(db.operation.name = "get job"))]
pub async fn get_job(
    db: &impl ConnectionTrait,
    query_scope: &Scope,
    job_id: i64,
    settings: &ReadSettings,
    executions_limit: i64,
) -> Result<Option<JobHistoryOut>, DbError> {
    let mut conditions = Binds::new();
    apply_access(query_scope.access(), "r.name", &mut conditions);
    let id_placeholder = conditions.bind(Value::from(job_id));
    conditions.raw(format!("j.id = {id_placeholder}"));
    let mut prefix = row_prefix(EntityKind::Job, impact_since(settings), "");
    let filter = prefix.embed(conditions.into_fragment());
    let (sql, values) = prefix.into_parts();
    let Some(row) = one(db, format!("{sql}{filter}"), values).await? else {
        return Ok(None);
    };
    let stored_id: i32 = get(&row, "id")?;
    let repo_id: i32 = get(&row, "repo_id")?;
    let summary_job: bool = get(&row, "summary")?;
    let today = settings.today();
    let past = score_history::past_scores(db, EntityKind::Job, &[stored_id], today).await?;
    let score = score(get(&row, "flakiness_score")?, "flakiness_score")?;
    let job = job_out(
        &row,
        trend_for(score.as_f64(), past.get(&stored_id).copied()),
    )?;

    let exec_sql = "SELECT * FROM job_executions WHERE job_id = $1 \
         ORDER BY id DESC LIMIT $2";
    let exec_rows = rows(
        db,
        exec_sql,
        vec![Value::from(stored_id), Value::from(executions_limit)],
    )
    .await?;
    let ci_job_ids: Vec<String> = exec_rows
        .iter()
        .map(|row| get::<String>(row, "ci_job_id"))
        .collect::<Result<_, _>>()?;
    let explained = explained_ci_job_ids(db, repo_id, &ci_job_ids).await?;
    let runners = runner_stats(db, query_scope, stored_id, settings.score_window).await?;

    let mut histories = job_executions_out(&exec_rows, &explained)?;
    if !histories.failed_ci_to_exec.is_empty() {
        let mut by_exec = explaining_tests(db, repo_id, &histories.failed_ci_to_exec).await?;
        for execution in &mut histories.executions {
            if let Some(found) = by_exec.remove(&execution.id) {
                execution.explained_by = found;
            }
        }
    }
    if summary_job {
        attach_explaining_siblings(db, repo_id, &mut histories.executions).await?;
    }

    let history = score_history::window_rows(db, EntityKind::Job, stored_id, today).await?;
    Ok(Some(JobHistoryOut {
        job,
        unexplained_failures: histories.unexplained,
        explained_failures: histories.explained,
        executions: histories.executions,
        runners,
        score_history: history.iter().map(score_point).collect(),
    }))
}

/// The mapped Job executions, the failure counts and the explained map.
struct JobExecutions {
    /// The executions, newest first.
    executions: Vec<JobExecutionOut>,
    /// Failures nothing explained.
    unexplained: i64,
    /// Failures a failing Test or a failed sibling explained.
    explained: i64,
    /// Each explained `ci_job_id` and the execution it belongs to.
    failed_ci_to_exec: BTreeMap<String, i64>,
}

/// Maps the stored Job executions, labelling each failure's outcome.
fn job_executions_out(
    exec_rows: &[QueryResult],
    explained: &BTreeSet<String>,
) -> Result<JobExecutions, DbError> {
    let mut failed_ci_to_exec: BTreeMap<String, i64> = BTreeMap::new();
    let mut executions = Vec::with_capacity(exec_rows.len());
    let mut unexplained: i64 = 0;
    let mut explained_failures: i64 = 0;
    for execution in exec_rows {
        let status: String = get(execution, "status")?;
        let ci_job_id: String = get(execution, "ci_job_id")?;
        let outcome = match JobStatus::from_stored(&status) {
            JobStatus::Failed => {
                if explained.contains(&ci_job_id) {
                    explained_failures += 1;
                    let _ =
                        failed_ci_to_exec.insert(ci_job_id.clone(), get::<i64>(execution, "id")?);
                    JobOutcome::Explained
                } else {
                    unexplained += 1;
                    JobOutcome::Failed
                }
            }
            JobStatus::Passed => JobOutcome::Passed,
            JobStatus::Skipped => JobOutcome::Skipped,
        };
        executions.push(JobExecutionOut {
            id: get(execution, "id")?,
            status,
            outcome,
            commit_sha: get(execution, "commit_sha")?,
            branch: get(execution, "branch")?,
            ci_run_id: ci_run_id(&get::<String>(execution, "ci_run_id")?, "ci_run_id")?,
            ci_run_attempt: i64::from(get::<i32>(execution, "ci_run_attempt")?),
            ci_job_id,
            url: job_url(&get::<String>(execution, "url")?),
            runner_name: get(execution, "runner_name")?,
            runner_labels: runner_labels(execution)?,
            started_at: optional_timestamp(execution, "started_at")?,
            completed_at: optional_timestamp(execution, "completed_at")?,
            created_at: timestamp(execution, "created_at")?,
            explained_by: Vec::new(),
            explained_by_jobs: Vec::new(),
        });
    }
    Ok(JobExecutions {
        executions,
        unexplained,
        explained: explained_failures,
        failed_ci_to_exec,
    })
}

/// Lists the sibling Jobs that explain a Summary Job's failed executions.
async fn attach_explaining_siblings(
    db: &impl ConnectionTrait,
    repo_id: i32,
    executions: &mut [JobExecutionOut],
) -> Result<(), DbError> {
    let pairs: Vec<CiRunAttempt> = executions
        .iter()
        .filter(|execution| {
            execution.outcome == JobOutcome::Explained
                && JobStatus::from_stored(&execution.status) == JobStatus::Failed
        })
        .map(CiRunAttempt::of)
        .collect();
    let by_pair = summary_explaining_siblings(db, repo_id, &pairs).await?;
    for execution in executions {
        if execution.outcome == JobOutcome::Explained
            && let Some(siblings) = by_pair.get(&CiRunAttempt::of(execution))
        {
            execution.explained_by_jobs.clone_from(siblings);
        }
    }
    Ok(())
}

/// The `runner_labels` column as the sorted, deduplicated label set.
fn runner_labels(row: &QueryResult) -> Result<Vec<String>, DbError> {
    let raw: JsonValue = get(row, "runner_labels")?;
    let mut labels: Vec<String> = raw.as_array().map_or_default(|labels| {
        labels
            .iter()
            .filter_map(|label| label.as_str().map(str::to_owned))
            .collect()
    });
    labels.sort_unstable();
    labels.dedup();
    Ok(labels)
}

/// The failing Tests that explain each failed Job execution, capped per execution.
#[expect(
    clippy::expect_used,
    reason = "the SQL selects only the ci_job_ids the maps were built from"
)]
async fn explaining_tests(
    db: &impl ConnectionTrait,
    repo_id: i32,
    failed_ci_to_exec: &BTreeMap<String, i64>,
) -> Result<BTreeMap<i64, Vec<ExplainingTestOut>>, DbError> {
    let wanted: Vec<String> = failed_ci_to_exec.keys().cloned().collect();
    let placeholders = placeholder_list(2, wanted.len());
    let sql = format!(
        "SELECT e.test_case_id, e.status, r.ci_job_id, p.name AS project, \
                t.classname, t.name \
           FROM test_executions e \
           JOIN test_runs r ON r.id = e.test_run_id \
           JOIN projects p ON p.id = r.project_id \
           JOIN test_cases t ON t.id = e.test_case_id \
          WHERE r.ci_job_id IN ({placeholders}) AND p.repo_id = $1 \
            AND e.status IN ('failed', 'error') \
          ORDER BY e.id DESC"
    );
    let mut values = vec![Value::from(repo_id)];
    values.extend(wanted.into_iter().map(Value::from));
    let mut by_exec: BTreeMap<i64, Vec<ExplainingTestOut>> = failed_ci_to_exec
        .values()
        .map(|exec_id| (*exec_id, Vec::new()))
        .collect();
    for row in rows(db, sql, values).await? {
        let ci_job_id: String = get(&row, "ci_job_id")?;
        let exec_id = failed_ci_to_exec
            .get(&ci_job_id)
            .expect("the SQL selected only requested ci_job_ids");
        let found = by_exec
            .get_mut(exec_id)
            .expect("by_exec was built from failed_ci_to_exec values");
        if found.len() >= EXPLAINED_TESTS_MAX {
            continue;
        }
        found.push(ExplainingTestOut {
            test_id: id(get::<i32>(&row, "test_case_id")?),
            project: get(&row, "project")?,
            classname: get(&row, "classname")?,
            name: get(&row, "name")?,
            status: execution_status(&get::<String>(&row, "status")?)?,
        });
    }
    Ok(by_exec)
}

/// One runner group: the Executions it ran and the failures nothing explained.
#[derive(Debug, Clone)]
struct RunnerStat {
    /// The sorted label set the group is named by.
    labels: Vec<String>,
    /// The runner name, for a group named by name rather than by labels.
    name: Option<String>,
    /// Executions the group ran.
    executions: i64,
    /// Failed Executions no failing Test or sibling Job explained.
    unexplained: i64,
}

impl RunnerStat {
    /// The share of this group's Executions that were unexplained failures.
    ///
    /// This is the one place the rate is computed and the one place that says why
    /// the cast is exact: a group holds Executions of one Job, of which the reads
    /// weigh at most the score window, and every count is far below `2^52`.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a runner group holds Execution counts, far below 2^52, so both casts are exact"
    )]
    fn unexplained_rate(&self) -> f64 {
        self.unexplained as f64 / self.executions as f64
    }
}

/// Job executions grouped by runner over the Job's newest `window` executions.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "runner stats", skip_all, fields(db.operation.name = "runner stats"))]
pub async fn runner_stats(
    db: &impl ConnectionTrait,
    scope: &Scope,
    job_id: i32,
    window: usize,
) -> Result<Vec<RunnerStatOut>, DbError> {
    let mut binds = Binds::new();
    let _ = binds.bind(int_array(&[job_id]));
    let _ = binds.bind(Value::from(i32::try_from(window).unwrap_or(i32::MAX)));
    apply_access(scope.access(), "repos.name", &mut binds);
    let filter = binds.suffix();
    let filter = filter.trim_start_matches(" WHERE ");
    let extra = if filter.is_empty() {
        String::new()
    } else {
        format!(" AND {filter}")
    };
    let sql = format!(
        "SELECT job_executions.runner_name, job_executions.runner_labels, \
                job_executions.status, {} AS explained \
           FROM job_executions \
           JOIN jobs ON jobs.id = job_executions.job_id \
           JOIN pipelines ON pipelines.id = jobs.pipeline_id \
           JOIN repos ON repos.id = pipelines.repo_id \
          WHERE job_executions.id IN (SELECT w.id FROM ({}) AS w){}",
        job_execution_explained_sql(),
        job_window_ids_overall_sql(),
        extra
    );
    let rows = rows(db, sql, binds.into_values()).await?;
    let mut stats = tally_runners(&rows)?;
    rank_runners(&mut stats);
    Ok(stats
        .into_iter()
        .take(RUNNER_STATS_LIMIT)
        .map(runner_stat_out)
        .collect())
}

/// Groups the query's rows by runner: one group per label set, plus one per
/// runner name that appeared at least twice.
///
/// A name seen once says nothing about a runner being worse than another, so it
/// only reaches the table through its label set; the labels it carried are folded
/// into the named group so the row still shows what the runner ran on.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a row holds no runner name, labels, status or
/// explanation flag.
fn tally_runners(rows: &[QueryResult]) -> Result<Vec<RunnerStat>, DbError> {
    let mut label_counts: BTreeMap<Vec<String>, RunnerCounts> = BTreeMap::new();
    let mut name_counts: BTreeMap<String, RunnerCounts> = BTreeMap::new();
    let mut name_labels: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in rows {
        let runner_name: String = get(row, "runner_name")?;
        let labels = runner_labels(row)?;
        let status: String = get(row, "status")?;
        let explained: bool = get(row, "explained")?;
        let unexplained =
            i64::from(JobStatus::from_stored(&status) == JobStatus::Failed && !explained);
        let counts = label_counts.entry(labels.clone()).or_default();
        counts.executions += 1;
        counts.unexplained += unexplained;
        if !runner_name.is_empty() {
            let counts = name_counts.entry(runner_name.clone()).or_default();
            counts.executions += 1;
            counts.unexplained += unexplained;
            name_labels.entry(runner_name).or_default().extend(labels);
        }
    }
    let mut stats: Vec<RunnerStat> = Vec::new();
    for (labels, counts) in label_counts {
        stats.push(RunnerStat {
            labels,
            name: None,
            executions: counts.executions,
            unexplained: counts.unexplained,
        });
    }
    for (name, counts) in name_counts {
        if counts.executions < 2 {
            continue;
        }
        stats.push(RunnerStat {
            labels: name_labels
                .get(&name)
                .map_or_default(|labels| labels.iter().cloned().collect()),
            name: Some(name),
            executions: counts.executions,
            unexplained: counts.unexplained,
        });
    }
    Ok(stats)
}

/// Puts the groups worst-first: highest unexplained rate, then most Executions,
/// then labels, then runner name.
fn rank_runners(stats: &mut [RunnerStat]) {
    stats.sort_by(|left, right| {
        left.unexplained_rate()
            .partial_cmp(&right.unexplained_rate())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.executions.cmp(&right.executions))
            .then_with(|| left.labels.cmp(&right.labels))
            .then_with(|| {
                left.name
                    .as_deref()
                    .unwrap_or_default()
                    .cmp(right.name.as_deref().unwrap_or_default())
            })
            .reverse()
    });
}

/// One tallied group as the row the Job detail page shows.
fn runner_stat_out(stat: RunnerStat) -> RunnerStatOut {
    RunnerStatOut {
        labels: stat.labels,
        runner_name: stat.name,
        executions: stat.executions,
        unexplained_failures: stat.unexplained,
    }
}

/// The Jobs dashboard's headline counts.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "job summary", skip_all, fields(db.operation.name = "job summary"))]
pub async fn job_summary(
    db: &impl ConnectionTrait,
    scope: &Scope,
    settings: &ReadSettings,
) -> Result<JobSummaryOut, DbError> {
    let threshold = settings.flake_threshold;
    // The Job descriptor names no Project column, so this binds the Repo alone
    // even for a scope that also names a Project: in a Jobs statement `p` is the
    // pipelines table.
    let scoped = |binds: &mut Binds| apply_scope(scope, entity(EntityKind::Job), binds);
    let counts = headline_counts(db, entity(EntityKind::Job), "job summary", &scoped).await?;

    let today = settings.today();
    let new_flaky = new_flaky_count(db, entity(EntityKind::Job), threshold, today, &scoped).await?;

    let (executions_30d, failures_30d) =
        window_sums(db, entity(EntityKind::Job), today, &scoped).await?;

    let mut pipelines_in = Binds::new();
    scoped(&mut pipelines_in);
    let pipelines_sql = format!(
        "SELECT DISTINCT p.name AS pipeline \
           FROM pipelines p JOIN repos r ON r.id = p.repo_id{} \
          ORDER BY p.name",
        pipelines_in.suffix()
    );
    let mut pipelines = Vec::new();
    for row in rows(db, pipelines_sql, pipelines_in.into_values()).await? {
        pipelines.push(get::<String>(&row, "pipeline")?);
    }

    Ok(JobSummaryOut {
        total_jobs: counts.total,
        flaky_jobs: counts.flaky,
        suspect_jobs: counts.suspect,
        confirmed_flaky_jobs: counts.proven,
        new_flaky_7d: new_flaky,
        job_executions_30d: executions_30d,
        job_failures_30d: failures_30d,
        flake_threshold: threshold,
        pipelines,
    })
}

/// Case-insensitive literal substring over a Job's and its Pipeline's name; worst first.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "search jobs", skip_all, fields(db.operation.name = "search jobs"))]
pub async fn search_jobs(
    db: &impl ConnectionTrait,
    scope: &Scope,
    query: &str,
    settings: &ReadSettings,
    limit: i64,
) -> Result<Vec<JobOut>, DbError> {
    let rows = search(db, EntityKind::Job, scope, query, settings, limit).await?;
    read_items(db, EntityKind::Job, &rows, settings, |row, trend| {
        job_out(row, trend)
    })
    .await
}

/// Exact-match lookup of a Job by name, and optionally Pipeline name.
///
/// The scope names the Rows the lookup reads, and a Job's scope names a Repo: a
/// Job belongs to its Repo through its Pipeline, so no Project reaches this read.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "find job ids", skip_all, fields(db.operation.name = "find job ids"))]
pub async fn find_job_ids(
    db: &impl ConnectionTrait,
    scope: &Scope,
    name: &str,
    pipeline: Option<&str>,
) -> Result<Vec<i64>, DbError> {
    find_ids(db, EntityKind::Job, scope, name, pipeline).await
}
