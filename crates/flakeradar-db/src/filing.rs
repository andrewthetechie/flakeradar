//! The rows the issue filer selects: its gate, its candidates and its notes.
//!
//! The GitHub filer decides *what* to file and *how* to say it; which rows
//! qualify is a question about the schema, so those statements live here. Three
//! selections make up the module: the Tests and Jobs that pass [`FilingGate`],
//! the newest Executions an issue body quotes, and the linked rows whose fix
//! appears to hold ([`note_candidates`]).
//!
//! Every selection chunks its ids at [`crate::CHUNK`], so one statement never
//! carries more binds than a PostgreSQL statement accepts.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use chrono::{DateTime, FixedOffset, Utc};
use flakeradar_core::{
    model::EntityKind, model::ExecutionStatus, types::Fingerprint, types::Score,
};
use sea_orm::sea_query::Value;
use sea_orm::{ConnectionTrait, QueryResult};

use crate::attribution::{int_array, test_window_ids_overall_sql, unexplained_failure_counts};
use crate::batching::chunks;
use crate::decision::DecisionKind;
use crate::error::DbError;
use crate::issue_links::{fix_unnoted, unlinked};
use crate::sql::{Fragment, execution_status, fingerprint, get, rows, score};
use crate::trackers::{self, ResolveAssignmentError};

/// The gate every fileable row must pass, as one value.
///
/// Each field is one configured minimum; `min_failures` of `0` skips the failure
/// count, and `fixed_streak` set to `Some` excludes rows whose Clean streak has
/// already reached the fixed-note threshold, because such a row has no live flake
/// to file.
#[derive(Debug, Clone, Copy)]
pub struct FilingGate {
    /// The Flakiness score every row must reach.
    pub min_score: f64,
    /// The Proven flake count every row must reach.
    pub min_proven_flakes: i64,
    /// The recent failure count every row must reach; `0` skips the check.
    pub min_failures: i64,
    /// The Clean streak at which a fix holds rather than files; `None` disables it.
    pub fixed_streak: Option<i64>,
}

impl FilingGate {
    /// The gate these minimums state.
    #[must_use]
    pub fn new(
        min_score: f64,
        min_proven_flakes: i64,
        min_failures: i64,
        fixed_streak: Option<i64>,
    ) -> Self {
        Self {
            min_score,
            min_proven_flakes,
            min_failures,
            fixed_streak,
        }
    }
}

/// One Test as the issue body reads it.
#[derive(Debug, Clone)]
pub struct TestRow {
    /// The Test's id.
    pub id: i32,
    /// The classname the runner reported.
    pub classname: String,
    /// The Test's name.
    pub name: String,
    /// The suite the runner reported.
    pub suite: String,
    /// The file the Test is defined in.
    pub file: Option<String>,
    /// The line the Test is defined on.
    pub line: Option<i32>,
    /// The Test's stable identity hash.
    pub fingerprint: Fingerprint,
    /// The Flakiness score.
    pub flakiness_score: Score,
    /// The Proven flake count.
    pub confirmed_flake_count: i32,
}

/// One Job as the issue body reads it.
#[derive(Debug, Clone)]
pub struct JobRow {
    /// The Job's id.
    pub id: i32,
    /// The Job's name within its Pipeline.
    pub name: String,
    /// The Flakiness score.
    pub flakiness_score: Score,
    /// The Proven flake count.
    pub confirmed_flake_count: i32,
}

/// Reads the columns an issue body needs from one Test row.
fn test_row(row: &QueryResult) -> Result<TestRow, DbError> {
    Ok(TestRow {
        id: get(row, "id")?,
        classname: get(row, "classname")?,
        name: get(row, "name")?,
        suite: get(row, "suite")?,
        file: get(row, "file")?,
        line: get(row, "line")?,
        fingerprint: fingerprint(&get::<String>(row, "fingerprint")?, "fingerprint")?,
        flakiness_score: score(get(row, "flakiness_score")?, "flakiness_score")?,
        confirmed_flake_count: get(row, "confirmed_flake_count")?,
    })
}

/// Reads the columns a Job issue body needs.
fn job_row(row: &QueryResult) -> Result<JobRow, DbError> {
    Ok(JobRow {
        id: get(row, "id")?,
        name: get(row, "name")?,
        flakiness_score: score(get(row, "flakiness_score")?, "flakiness_score")?,
        confirmed_flake_count: get(row, "confirmed_flake_count")?,
    })
}

/// One recent Execution of a Test, with the Run it is in.
#[derive(Debug, Clone)]
pub struct RecentExecution {
    /// The Execution's outcome.
    pub status: ExecutionStatus,
    /// The Failure message.
    pub message: String,
    /// The Failure details.
    pub details: Option<String>,
    /// The Run's commit.
    pub commit_sha: String,
    /// The Run's branch.
    pub branch: String,
    /// When the Execution ran.
    pub created_at: DateTime<Utc>,
}

/// The newest Executions of one Test, newest first, at most `limit` of them.
///
/// "Newest" is by Execution id, which is the order the Runs were processed in,
/// so the read is stable however the rows are stored.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "recent executions", skip_all, fields(db.operation.name = "recent executions"))]
pub async fn recent_executions(
    db: &impl ConnectionTrait,
    test_id: i32,
    limit: i64,
) -> Result<Vec<RecentExecution>, DbError> {
    let sql = format!(
        "SELECT e.status, e.message, e.details, e.created_at, r.commit_sha, r.branch \
         FROM test_executions e JOIN test_runs r ON r.id = e.test_run_id \
         WHERE e.test_case_id = $1 ORDER BY e.id DESC LIMIT {limit}"
    );
    let mut recent = Vec::new();
    for row in rows(db, sql, vec![Value::from(test_id)]).await? {
        let created: DateTime<FixedOffset> = get(&row, "created_at")?;
        recent.push(RecentExecution {
            status: execution_status(&get::<String>(&row, "status")?)?,
            message: get(&row, "message")?,
            details: get(&row, "details")?,
            commit_sha: get(&row, "commit_sha")?,
            branch: get(&row, "branch")?,
            created_at: created.with_timezone(&Utc),
        });
    }
    Ok(recent)
}

/// The failed/error Executions per Test over its newest `window` Executions.
///
/// The window is the overall one, with no Default-branch arm, so older
/// Default-branch failures that the newest `window` Executions no longer reach do
/// not count.
#[tracing::instrument(target = "flakeradar_otel", name = "window failures", skip_all, fields(db.operation.name = "window failures"))]
async fn window_failures(
    db: &impl ConnectionTrait,
    test_ids: &[i32],
    window: usize,
) -> Result<BTreeMap<i32, i64>, DbError> {
    let mut counts = BTreeMap::new();
    for chunk in chunks(test_ids) {
        let sql = format!(
            "SELECT e.test_case_id, e.status FROM test_executions e \
             WHERE e.id IN (SELECT w.id FROM ({}) AS w)",
            test_window_ids_overall_sql()
        );
        let window = i64::try_from(window).unwrap_or(i64::MAX);
        let values = vec![int_array(chunk), Value::from(window)];
        for row in rows(db, sql, values).await? {
            let status: String = get(&row, "status")?;
            if ExecutionStatus::from_wire(&status).is_some_and(ExecutionStatus::is_failing) {
                *counts.entry(get::<i32>(&row, "test_case_id")?).or_insert(0) += 1;
            }
        }
    }
    Ok(counts)
}

/// One Test that meets the filing gate and still has no open issue.
#[derive(Debug, Clone)]
pub struct TestCandidate {
    /// The Test itself.
    pub test: TestRow,
    /// The Repo's `owner/name` or `group/subgroup/name`.
    pub repo: String,
    /// The Project's name.
    pub project: String,
    /// The Project root.
    pub root: String,
    /// The Tracker the Repo currently resolves to.
    pub tracker_id: i32,
    /// The effective Destination for a new link.
    pub destination: String,
}

/// One Job that meets the filing gate and still has no open issue.
#[derive(Debug, Clone)]
pub struct JobCandidate {
    /// The Job itself.
    pub job: JobRow,
    /// The Pipeline's name.
    pub pipeline: String,
    /// The Repo's `owner/name` or `group/subgroup/name`.
    pub repo: String,
    /// The Tracker the Repo currently resolves to.
    pub tracker_id: i32,
    /// The effective Destination for a new link.
    pub destination: String,
}

/// The clauses [`FilingGate`] adds to a candidate query, over the rows aliased `alias`.
///
/// The answer begins with `" AND "` and ends with the unlinked filter, the fixed-streak
/// bound and the acknowledgement, so a caller that bound its id chunk first appends it
/// directly. It mints the placeholders it names in bind order — the score minimum, the
/// Proven flake minimum, the streak bound when the gate sets one, then the
/// acknowledgement instant — so a caller takes the numbers from [`Fragment::bind`]
/// instead of counting `$n` by hand.
///
/// This comparison is the filing gate (`ISSUE_MIN_SCORE`): a score, not a
/// tier. A row whose tier is merely suspect files nothing, so `flaky_since` is not what
/// these queries read.
fn gate_clauses(
    binds: &mut Fragment,
    gate: &FilingGate,
    alias: &str,
    kind: EntityKind,
    now: DateTime<FixedOffset>,
) -> String {
    let min_score = binds.bind(Value::from(gate.min_score));
    let proven = binds.bind(Value::from(
        i32::try_from(gate.min_proven_flakes).unwrap_or(i32::MAX),
    ));
    let fixed = match gate.fixed_streak {
        Some(streak) => {
            let bound = binds.bind(Value::from(i32::try_from(streak).unwrap_or(i32::MAX)));
            format!(" AND {alias}.clean_streak < {bound}")
        }
        None => String::new(),
    };
    let ack = format!(
        " AND {}",
        binds.embed(DecisionKind::Acknowledge.lapsed_condition(alias, now))
    );
    let unlinked = unlinked(alias, kind);
    format!(
        " AND {alias}.flakiness_score >= {min_score} \
         AND {alias}.confirmed_flake_count >= {proven} AND {unlinked}{fixed}{ack}"
    )
}

/// Resolves one Repo's Tracker and Destination, caching the answer for the batch.
#[tracing::instrument(target = "flakeradar_otel", name = "resolved for repo", skip_all, fields(db.operation.name = "resolved for repo"))]
async fn resolved_for_repo(
    db: &impl ConnectionTrait,
    repo: &str,
    now: DateTime<Utc>,
    cache: &mut BTreeMap<String, Option<(i32, String)>>,
) -> Result<Option<(i32, String)>, DbError> {
    if let Some(found) = cache.get(repo) {
        return Ok(found.clone());
    }
    let found = match trackers::resolve_assignment(db, repo, now).await {
        Ok((tracker, destination)) if tracker.enabled => Some((tracker.id, destination)),
        Ok(_) | Err(ResolveAssignmentError::Refused(_)) => None,
        Err(ResolveAssignmentError::Database(error)) => return Err(error),
    };
    let _ = cache.insert(repo.to_owned(), found.clone());
    Ok(found)
}

/// The Tests that meet `gate` and still have no open issue.
///
/// `window` is the number of newest Executions the failure minimum counts over,
/// read only when the gate sets one. `now` is the instant the gate compares an
/// acknowledgement against: a row acknowledged past it files nothing.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "filing test candidates", skip_all, fields(db.operation.name = "filing test candidates"))]
pub async fn test_candidates(
    db: &impl ConnectionTrait,
    test_ids: &[i32],
    gate: &FilingGate,
    window: usize,
    now: DateTime<FixedOffset>,
) -> Result<Vec<TestCandidate>, DbError> {
    let mut candidates = Vec::new();
    let mut assignments = BTreeMap::new();
    let now_utc = now.with_timezone(&Utc);
    for chunk in chunks(test_ids) {
        // The id chunk binds first, so every clause the gate adds lands after it.
        let mut binds = Fragment::new(String::new());
        let ids = binds.bind(int_array(chunk));
        let clauses = gate_clauses(&mut binds, gate, "t", EntityKind::Test, now);
        let sql = format!(
            "SELECT t.*, p.name AS project_name, p.root AS root, r.name AS repo_name \
             FROM test_cases t JOIN projects p ON p.id = t.project_id \
             JOIN repos r ON r.id = p.repo_id \
             WHERE t.id = ANY({ids}::INTEGER[]){clauses} \
             ORDER BY t.id"
        );
        for row in rows(db, sql, binds.values().to_vec()).await? {
            let repo: String = get(&row, "repo_name")?;
            let Some((tracker_id, destination)) =
                resolved_for_repo(db, &repo, now_utc, &mut assignments).await?
            else {
                continue;
            };
            candidates.push(TestCandidate {
                test: test_row(&row)?,
                repo,
                project: get(&row, "project_name")?,
                root: get(&row, "root")?,
                tracker_id,
                destination,
            });
        }
    }
    if gate.min_failures > 0 {
        let ids: Vec<i32> = candidates
            .iter()
            .map(|candidate| candidate.test.id)
            .collect();
        let failures = window_failures(db, &ids, window).await?;
        candidates.retain(|candidate| {
            failures
                .get(&candidate.test.id)
                .is_some_and(|count| *count >= gate.min_failures)
        });
    }
    Ok(candidates)
}

/// The Jobs that meet `gate` and still have no open issue.
///
/// `now` is the instant the gate compares an acknowledgement against: a Job
/// acknowledged past it files nothing.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "filing job candidates", skip_all, fields(db.operation.name = "filing job candidates"))]
pub async fn job_candidates(
    db: &impl ConnectionTrait,
    job_ids: &[i32],
    gate: &FilingGate,
    window: usize,
    now: DateTime<FixedOffset>,
) -> Result<Vec<JobCandidate>, DbError> {
    let mut candidates = Vec::new();
    let mut assignments = BTreeMap::new();
    let now_utc = now.with_timezone(&Utc);
    for chunk in chunks(job_ids) {
        // The id chunk binds first, so every clause the gate adds lands after it.
        let mut binds = Fragment::new(String::new());
        let ids = binds.bind(int_array(chunk));
        let clauses = gate_clauses(&mut binds, gate, "j", EntityKind::Job, now);
        let sql = format!(
            "SELECT j.*, p.name AS pipeline_name, r.name AS repo_name \
             FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id \
             JOIN repos r ON r.id = p.repo_id \
             WHERE j.id = ANY({ids}::INTEGER[]){clauses} \
             ORDER BY j.id"
        );
        for row in rows(db, sql, binds.values().to_vec()).await? {
            let repo: String = get(&row, "repo_name")?;
            let Some((tracker_id, destination)) =
                resolved_for_repo(db, &repo, now_utc, &mut assignments).await?
            else {
                continue;
            };
            candidates.push(JobCandidate {
                job: job_row(&row)?,
                pipeline: get(&row, "pipeline_name")?,
                repo,
                tracker_id,
                destination,
            });
        }
    }
    if gate.min_failures > 0 {
        let ids: Vec<i32> = candidates
            .iter()
            .map(|candidate| candidate.job.id)
            .collect();
        let failures = unexplained_failure_counts(db, &ids, window).await?;
        candidates.retain(|candidate| {
            failures
                .get(&candidate.job.id)
                .is_some_and(|count| i64::from(*count) >= gate.min_failures)
        });
    }
    Ok(candidates)
}

/// One linked row the fixed-note step selected.
#[derive(Debug, Clone)]
pub struct NoteCandidate {
    /// Whether the row is a Test or a Job.
    pub target: EntityKind,
    /// The Test's or Job's id.
    pub entity_id: i32,
    /// The Repo's `owner/name` or `group/subgroup/name`.
    pub repo: String,
    /// The Repo's Default branch, when it is known.
    pub default_branch: Option<String>,
    /// The Clean streak the comment names.
    pub clean_streak: i32,
    /// The Flakiness score the comment names.
    pub score: Score,
    /// The Tracker holding the issue.
    pub tracker_id: i32,
    /// The stored issue id.
    pub issue_id: String,
    /// The issue's Destination.
    pub destination: String,
    /// The issue's display key.
    pub key: String,
}

/// The fixed-note selection for one entity: both statements name their columns
/// the same way (`id`, `number`, `clean_streak`, `flakiness_score`, `repo_name`,
/// `default_branch`), so [`note_candidates`] reads either with one mapper.
fn note_statement(kind: EntityKind) -> String {
    match kind {
        EntityKind::Test => {
            let fix = fix_unnoted("t", EntityKind::Test);
            format!(
                "SELECT t.id AS id, il.tracker_id, il.issue_id AS issue_id, \
                 il.destination AS destination, il.key AS issue_key, t.clean_streak, \
                 t.flakiness_score, r.name AS repo_name, r.default_branch \
                 FROM test_cases t JOIN projects p ON p.id = t.project_id \
                 JOIN repos r ON r.id = p.repo_id \
                 JOIN issue_links il ON il.test_case_id = t.id AND il.state = 'open' \
                 JOIN trackers tr ON tr.id = il.tracker_id AND tr.enabled \
                 WHERE t.id = ANY($1::INTEGER[]) AND {fix} \
                 AND t.clean_streak >= $2 ORDER BY t.id"
            )
        }
        EntityKind::Job => {
            let fix = fix_unnoted("j", EntityKind::Job);
            format!(
                "SELECT j.id AS id, il.tracker_id, il.issue_id AS issue_id, \
                 il.destination AS destination, il.key AS issue_key, j.clean_streak, \
                 j.flakiness_score, r.name AS repo_name, r.default_branch \
                 FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id \
                 JOIN repos r ON r.id = p.repo_id \
                 JOIN issue_links il ON il.job_id = j.id AND il.state = 'open' \
                 JOIN trackers tr ON tr.id = il.tracker_id AND tr.enabled \
                 WHERE j.id = ANY($1::INTEGER[]) AND {fix} \
                 AND j.clean_streak >= $2 ORDER BY j.id"
            )
        }
    }
}

/// The linked rows of `kind` at the note threshold whose fix has not been noted yet.
///
/// The Tests and the Jobs are two statements because they read different tables,
/// and one mapper, because every column the note needs is named the same in both.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "filing note candidates", skip_all, fields(db.operation.name = "filing note candidates"))]
pub async fn note_candidates(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    ids: &[i32],
    fixed_streak: i64,
) -> Result<Vec<NoteCandidate>, DbError> {
    let sql = note_statement(kind);
    let threshold = i32::try_from(fixed_streak).unwrap_or(i32::MAX);
    let mut candidates = Vec::new();
    for chunk in chunks(ids) {
        let values = vec![int_array(chunk), Value::from(threshold)];
        for row in rows(db, sql.as_str(), values).await? {
            candidates.push(NoteCandidate {
                target: kind,
                entity_id: get(&row, "id")?,
                repo: get(&row, "repo_name")?,
                default_branch: get(&row, "default_branch")?,
                clean_streak: get(&row, "clean_streak")?,
                score: score(get(&row, "flakiness_score")?, "flakiness_score")?,
                tracker_id: get(&row, "tracker_id")?,
                issue_id: get(&row, "issue_id")?,
                destination: get(&row, "destination")?,
                key: get(&row, "issue_key")?,
            });
        }
    }
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    //! The filing gate's clauses, checked as text and without a database.

    use super::{FilingGate, Fragment, gate_clauses};
    use chrono::DateTime;
    use flakeradar_core::model::EntityKind;
    use sea_orm::sea_query::Value;

    /// Both arms of the streak: the tail names the two minimums, the unlinked
    /// filter, the streak bound and the acknowledgement, in that bind order, and a
    /// gate without a fixed streak binds no streak value at all.
    #[test]
    fn the_gate_clauses_render_the_whole_gate_in_bind_order() {
        let now = DateTime::parse_from_rfc3339("2026-11-01T12:00:00+00:00")
            .expect("a fixed instant for the gate");
        let gate = FilingGate::new(0.5, 2, 0, Some(2));
        let mut binds = Fragment::new(String::new());
        assert_eq!(
            gate_clauses(&mut binds, &gate, "t", EntityKind::Test, now),
            " AND t.flakiness_score >= $1 AND t.confirmed_flake_count >= $2 \
             AND NOT EXISTS (SELECT 1 FROM issue_links il WHERE il.test_case_id = t.id \
             AND il.state <> 'closed') AND t.clean_streak < $3 \
             AND (t.acknowledged_until IS NULL OR t.acknowledged_until <= $4)"
        );
        assert_eq!(
            binds.values(),
            [
                Value::from(0.5_f64),
                Value::from(2_i32),
                Value::from(2_i32),
                Value::from(now)
            ]
            .as_slice()
        );

        let mut unstreaked = Fragment::new(String::new());
        let gate = FilingGate::new(0.5, 2, 0, None);
        assert_eq!(
            gate_clauses(&mut unstreaked, &gate, "t", EntityKind::Test, now),
            " AND t.flakiness_score >= $1 AND t.confirmed_flake_count >= $2 \
             AND NOT EXISTS (SELECT 1 FROM issue_links il WHERE il.test_case_id = t.id \
             AND il.state <> 'closed') \
             AND (t.acknowledged_until IS NULL OR t.acknowledged_until <= $3)"
        );
        assert_eq!(
            unstreaked.values(),
            [Value::from(0.5_f64), Value::from(2_i32), Value::from(now)].as_slice(),
            "the instant lands at $3 with no streak clause before it"
        );
    }
}
