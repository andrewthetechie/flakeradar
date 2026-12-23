//! The Test/Job axis stated once: the scored table's name, its alias, its
//! `SELECT` list, its joins, the Score-history table and owner column, and the
//! per-entity words a read statement splices into its own SQL.
//!
//! [`EntityKind`] has two variants, so [`entity`] answers each with one
//! descriptor. A third entity means one new `entity()` arm plus its descriptor:
//! the statements that read it need no new arm, because they ask the descriptor
//! for every per-entity word they name.
//!
//! Every string is the text the statements serve, copied as it stood, so no
//! query changes shape by being built here. Two fields hold a join because one
//! string cannot be both spellings: `from` carries the `FROM` keyword, which the
//! leaderboard splices whole, while `tally_from` omits it, because the count
//! statements write `FROM` before interpolating it.
//!
//! The module also holds what the descriptor makes possible on its own: the
//! impact fragment every leaderboard statement joins, the one-row and locked
//! one-row statements, and the row mappers they answer. A read module imports
//! those instead of spelling the statement again.

// Rust guideline compliant 2026-07-21

use chrono::{DateTime, Duration, Utc};
use flakeradar_core::{
    classify::FailureCategory, dto::JobOut, dto::TestOut, helpers::escape_like, helpers::is_broken,
    helpers::tier_for, model::EntityKind, model::Tier, model::Trend, tracker::IssueOut,
    tracker::IssueState, tracker::TrackerKind, types::Score,
};
use sea_orm::{ConnectionTrait, QueryResult, Value};

use crate::attribution::job_execution_explained_sql;
use crate::error::DbError;
use crate::reads::{IMPACT_DAYS, ReadSettings};
use crate::sql::{
    Fragment, execution_status, fingerprint, get, id, one, optional_timestamp, score, timestamp,
};

/// What the read statements need to know about one scored entity.
pub(crate) struct Entity {
    /// The entity the descriptor is about.
    pub(crate) kind: EntityKind,
    /// The scored table's name, as the migration creates it.
    pub(crate) table: &'static str,
    /// The scored table's alias in the statements that read it.
    pub(crate) alias: &'static str,
    /// The row shape: the entity's columns, then the names of its parents.
    pub(crate) select: &'static str,
    /// The scored table joined to its parents, `FROM` keyword included.
    pub(crate) from: &'static str,
    /// The same join without the `FROM` keyword, for the headline counts.
    pub(crate) tally_from: &'static str,
    /// The Score history joined to the scored table and its parents.
    pub(crate) history_from: &'static str,
    /// The Score-history table that holds the entity's own history.
    pub(crate) history_table: &'static str,
    /// The column naming the owner: the Test's or the Job's id.
    pub(crate) owner_column: &'static str,
    /// The search condition for a caller's search text, holding the pattern bind.
    pub(crate) search: fn(&str) -> Fragment,
    /// The column an exact-name lookup narrows by: a Test's classname, a Job's
    /// Pipeline name.
    pub(crate) lookup_column: &'static str,
    /// The column a [`crate::reads::Scope`]'s Repo name binds against.
    pub(crate) scope_repo: &'static str,
    /// The column a [`crate::reads::Scope`]'s Project name binds against, or
    /// `None` when the entity's statements have no Project to narrow.
    ///
    /// A Jobs statement names no Project: its `p` is the **pipelines** table, so
    /// a Project bind must never be generated for a Job, and the descriptor is
    /// where that is stated.
    pub(crate) scope_project: Option<&'static str>,
    /// How the entity's queries are named in the error a statement that
    /// answered nothing gives: nothing for a Test, `job ` for a Job.
    pub(crate) prefix: &'static str,
    /// Whether only a GitHub Pipeline's entity can hold an Issue link (ADR 0008).
    pub(crate) provider_only: bool,
    /// The columns the quarantine decision stores, in the order its values bind,
    /// or `None` for an entity no quarantine can name. `None` is what makes a
    /// quarantine on a Job a pairing [`crate::decision::set_decision`] refuses,
    /// rather than a statement that would write nothing.
    pub(crate) quarantine: Option<&'static [&'static str]>,
    /// The columns the acknowledgement decision stores, in the order its values
    /// bind: the expiry, then the reason. Both scored tables state them.
    pub(crate) acknowledge: &'static [&'static str],
}

/// The case-insensitive literal substring search over a Test's identity.
///
/// One pattern bind covers every column, so the fragment spells `$1` in each arm
/// and holds the escaped pattern as its only value.
fn test_search(text: &str) -> Fragment {
    let mut fragment = Fragment::new(
        "(t.name ILIKE $1 ESCAPE '\\' \
         OR t.classname ILIKE $1 ESCAPE '\\' \
         OR t.file ILIKE $1 ESCAPE '\\')",
    );
    fragment.bind(Value::from(format!("%{}%", escape_like(text))));
    fragment
}

/// The case-insensitive literal substring search over a Job's name and Pipeline.
///
/// The one pattern bind covers both columns, as in [`test_search`].
fn job_search(text: &str) -> Fragment {
    let mut fragment =
        Fragment::new("(j.name ILIKE $1 ESCAPE '\\' OR p.name ILIKE $1 ESCAPE '\\')");
    fragment.bind(Value::from(format!("%{}%", escape_like(text))));
    fragment
}

/// The Tests leaderboard's and headline counts' descriptor.
const TEST: Entity = Entity {
    kind: EntityKind::Test,
    table: "test_cases",
    alias: "t",
    select: "SELECT t.*, p.name AS project_name, r.name AS repo_name",
    from: "FROM test_cases t \
     JOIN projects p ON p.id = t.project_id \
     JOIN repos r ON r.id = p.repo_id",
    tally_from: "test_cases t \
        JOIN projects p ON p.id = t.project_id \
        JOIN repos r ON r.id = p.repo_id",
    history_from: "test_score_history h \
        JOIN test_cases t ON t.id = h.test_case_id \
        JOIN projects p ON p.id = t.project_id \
        JOIN repos r ON r.id = p.repo_id",
    history_table: "test_score_history",
    owner_column: "test_case_id",
    search: test_search,
    lookup_column: "t.classname",
    scope_repo: "r.name",
    scope_project: Some("p.name"),
    prefix: "",
    provider_only: false,
    quarantine: Some(&[
        "quarantined",
        "quarantined_at",
        "quarantine_reason",
        "quarantine_expires_at",
    ]),
    acknowledge: &["acknowledged_until", "acknowledge_reason"],
};

/// The Jobs leaderboard's and headline counts' descriptor.
const JOB: Entity = Entity {
    kind: EntityKind::Job,
    table: "jobs",
    alias: "j",
    select: "SELECT j.*, p.name AS pipeline_name, p.provider AS provider, \
     p.repo_id AS repo_id, r.name AS repo_name",
    from: "FROM jobs j \
     JOIN pipelines p ON p.id = j.pipeline_id \
     JOIN repos r ON r.id = p.repo_id",
    tally_from: "jobs j \
        JOIN pipelines p ON p.id = j.pipeline_id \
        JOIN repos r ON r.id = p.repo_id",
    history_from: "job_score_history h \
        JOIN jobs j ON j.id = h.job_id \
        JOIN pipelines p ON p.id = j.pipeline_id \
        JOIN repos r ON r.id = p.repo_id",
    history_table: "job_score_history",
    owner_column: "job_id",
    search: job_search,
    lookup_column: "p.name",
    scope_repo: "r.name",
    scope_project: None,
    prefix: "job ",
    provider_only: true,
    quarantine: None,
    acknowledge: &["acknowledged_until", "acknowledge_reason"],
};

/// The Issue link columns a row statement selects, with their leading comma.
pub(crate) const ISSUE_COLUMNS: &str = ", tk.name AS issue_tracker_name, tk.kind AS issue_tracker_kind, \
     il.key AS issue_key, il.url AS issue_url, il.state AS issue_state";

/// The joins that bring a row's active Issue link and its Tracker, when one exists.
#[must_use]
pub(crate) const fn issue_join(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Test => {
            " LEFT JOIN issue_links il ON il.test_case_id = t.id AND il.state <> 'closed' \
             LEFT JOIN trackers tk ON tk.id = il.tracker_id"
        }
        EntityKind::Job => {
            " LEFT JOIN issue_links il ON il.job_id = j.id AND il.state <> 'closed' \
             LEFT JOIN trackers tk ON tk.id = il.tracker_id"
        }
    }
}

/// Whether `alias` has an active Issue link, as a `WHERE` condition.
#[must_use]
pub(crate) fn link_exists(alias: &str, kind: EntityKind) -> String {
    let column = match kind {
        EntityKind::Test => "test_case_id",
        EntityKind::Job => "job_id",
    };
    format!(
        "EXISTS (SELECT 1 FROM issue_links il WHERE il.{column} = {alias}.id \
         AND il.state <> 'closed')"
    )
}

/// The descriptor `kind` is scored by.
#[must_use]
pub(crate) const fn entity(kind: EntityKind) -> &'static Entity {
    match kind {
        EntityKind::Test => &TEST,
        EntityKind::Job => &JOB,
    }
}

/// The instant the impact window starts: [`IMPACT_DAYS`] before the settings' clock.
pub(crate) fn impact_since(settings: &ReadSettings) -> DateTime<Utc> {
    settings.clock.now().with_timezone(&Utc) - Duration::days(IMPACT_DAYS)
}

/// The three impact columns, to append to the `SELECT` list of a query that joins
/// [`impact_lateral_sql`].
pub(crate) const IMPACT_COLUMNS: &str =
    ", impact.impacted_runs, impact.impacted_branches, impact.time_lost_seconds";

/// The one home of the statement prefix that reads a scored entity's row: the
/// descriptor's `SELECT` list, the caller's `extra_select` columns, the impact
/// columns, the join, and the impact lateral for `since`.
///
/// The text ends with exactly one space, so a caller appends `WHERE …`. It owns
/// the lateral's window bind, so the caller's first [`Fragment::bind`] continues
/// the numbering. The row itself comes from [`entity_row`].
pub(crate) fn row_prefix(kind: EntityKind, since: DateTime<Utc>, extra_select: &str) -> Fragment {
    let descriptor = entity(kind);
    let (lateral, values) = impact_lateral_sql(kind, since).into_parts();
    let mut prefix = Fragment::new(format!(
        "{}{}{}{} {}{} {} ",
        descriptor.select,
        extra_select,
        ISSUE_COLUMNS,
        IMPACT_COLUMNS,
        descriptor.from,
        issue_join(kind),
        lateral
    ));
    for value in values {
        prefix.bind(value);
    }
    prefix
}

/// The SQL the impact fields add: one aggregate over the entity's failures in the
/// window, joined per row so a page reads it in the statement that fetches it.
///
/// The Test arm excludes the Runs infrastructure marking flagged as suspect: their
/// failures are not the Test's cost. The Job arm reuses the attribution rule the
/// Job score uses, so an explained failure costs the Job nothing.
///
/// The window's start is the fragment's one bind, so a caller embeds the lateral
/// into its own statement instead of spelling the instant as text: [`Fragment::bind`]
/// of the id continues the numbering, and [`crate::sql::Binds::embed`] moves the
/// cutoff past the filters' placeholders.
pub(crate) fn impact_lateral_sql(kind: EntityKind, since: DateTime<Utc>) -> Fragment {
    let descriptor = entity(kind);
    let (alias, table) = (descriptor.alias, descriptor.table);
    let aggregate = match kind {
        EntityKind::Test => format!(
            "SELECT count(DISTINCT r2.ci_run_id) FILTER (WHERE r2.ci_run_id <> '') \
                  AS impacted_runs, \
                  count(DISTINCT r2.branch) FILTER (WHERE r.default_branch IS NOT NULL \
                      AND r2.branch <> r.default_branch) AS impacted_branches, \
                  coalesce(sum(e2.duration), 0)::double precision AS time_lost_seconds \
             FROM test_executions e2 JOIN test_runs r2 ON r2.id = e2.test_run_id \
            WHERE e2.test_case_id = {alias}.id \
              AND e2.status IN ('failed', 'error') \
              AND NOT r2.infra_suspect \
              AND e2.created_at > $1"
        ),
        // The Job tables appear under their bare names: the outer query aliases
        // them, and [`job_execution_explained_sql`] states its rule for those.
        EntityKind::Job => format!(
            "SELECT count(DISTINCT job_executions.ci_run_id) \
                  FILTER (WHERE job_executions.ci_run_id <> '') AS impacted_runs, \
                  count(DISTINCT job_executions.branch) \
                      FILTER (WHERE r.default_branch IS NOT NULL \
                          AND job_executions.branch <> r.default_branch) \
                      AS impacted_branches, \
                  coalesce(sum(EXTRACT(EPOCH FROM \
                      (job_executions.completed_at - job_executions.started_at))), 0) \
                      ::double precision AS time_lost_seconds \
             FROM job_executions \
             JOIN {table} ON {table}.id = job_executions.job_id \
             JOIN pipelines ON pipelines.id = {table}.pipeline_id \
            WHERE job_executions.job_id = {alias}.id \
              AND job_executions.status = 'failed' \
              AND NOT ({}) \
              AND job_executions.created_at > $1",
            job_execution_explained_sql()
        ),
    };
    let mut fragment = Fragment::new(format!(
        " LEFT JOIN LATERAL ({aggregate}) AS impact ON true"
    ));
    fragment.bind(Value::from(since));
    fragment
}

/// Whether a Test first seen at `first_seen_at` is within the new-test window.
pub(crate) fn is_new(first_seen_at: DateTime<Utc>, settings: &ReadSettings) -> bool {
    first_seen_at
        > settings.clock.now().with_timezone(&Utc) - Duration::days(settings.new_test_days)
}

/// The Failure category one stored spelling names.
///
/// `failure_category` is free text in the baseline schema, so a row can hold a
/// word the five categories do not name. It reads as no category, which is the
/// same rule the summary's per-category counts apply.
pub(crate) fn stored_category(text: Option<&str>) -> Option<FailureCategory> {
    text.and_then(FailureCategory::from_wire)
}

/// The derived fields of one Test row: four read from it, four computed from
/// those, so a read states the rules once.
#[derive(Debug)]
pub(crate) struct TestFlags {
    /// The Flakiness score, validated as it is read.
    pub(crate) score: Score,
    /// Consecutive failures, newest first.
    pub(crate) fail_streak: i64,
    /// When the Test was first seen.
    pub(crate) first_seen_at: DateTime<Utc>,
    /// The tier the score falls in.
    pub(crate) tier: Tier,
    /// Whether the Fail streak reached the broken threshold.
    pub(crate) broken: bool,
    /// Whether the Test was first seen within the new-test window.
    pub(crate) new: bool,
}

/// Reads the derived fields of one Test row, computing the ones the row does not
/// store from the values it does.
///
/// `repo` names the Repo whose Issue the link points at: a row that carries its
/// own `repo_name` column passes that, a caller whose statement does not select
/// it passes the name it already holds.
pub(crate) fn test_flags(
    row: &QueryResult,
    _repo: &str,
    settings: &ReadSettings,
) -> Result<TestFlags, DbError> {
    let score = score(get(row, "flakiness_score")?, "flakiness_score")?;
    // The tier reads the row's stored flaky state, so a score that drifted back
    // under the Flake threshold still lists as flaky until the state clears.
    let flaky = optional_timestamp(row, "flaky_since")?.is_some();
    let fail_streak = i64::from(get::<i32>(row, "fail_streak")?);
    let first_seen_at = timestamp(row, "first_seen_at")?;
    Ok(TestFlags {
        tier: tier_for(score, flaky),
        broken: is_broken(fail_streak, settings.broken_streak),
        new: is_new(first_seen_at, settings),
        score,
        fail_streak,
        first_seen_at,
    })
}

/// Reads the active Issue link columns a row statement selected, when one exists.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] for a stored Tracker kind or state the
/// enums do not cover.
pub(crate) fn issue_out(row: &QueryResult) -> Result<Option<IssueOut>, DbError> {
    let key: Option<String> = get(row, "issue_key")?;
    let Some(key) = key else {
        return Ok(None);
    };
    let tracker: String = get(row, "issue_tracker_name")?;
    let kind_text: String = get(row, "issue_tracker_kind")?;
    let tracker_kind =
        TrackerKind::from_wire(&kind_text).ok_or_else(|| DbError::UnusableStoredValue {
            column: "trackers.kind",
            what: "a Tracker kind",
            detail: kind_text.clone(),
        })?;
    let state_text: String = get(row, "issue_state")?;
    let state = IssueState::from_wire(&state_text).ok_or_else(|| DbError::UnusableStoredValue {
        column: "issue_links.state",
        what: "an Issue link state",
        detail: state_text.clone(),
    })?;
    Ok(Some(IssueOut {
        tracker,
        tracker_kind,
        key,
        url: get(row, "issue_url")?,
        state,
    }))
}

/// Reads one Test row into its response shape.
pub(crate) fn test_out(
    row: &QueryResult,
    settings: &ReadSettings,
    trend: Option<Trend>,
) -> Result<TestOut, DbError> {
    let repo: String = get(row, "repo_name")?;
    let flags = test_flags(row, &repo, settings)?;
    Ok(TestOut {
        id: id(get(row, "id")?),
        repo,
        project: get(row, "project_name")?,
        fingerprint: fingerprint(&get::<String>(row, "fingerprint")?, "fingerprint")?,
        suite: get(row, "suite")?,
        classname: get(row, "classname")?,
        name: get(row, "name")?,
        file: get(row, "file")?,
        line: get::<Option<i32>>(row, "line")?.map(id),
        flakiness_score: flags.score,
        tier: flags.tier,
        confirmed_flake_count: i64::from(get::<i32>(row, "confirmed_flake_count")?),
        failure_category: stored_category(
            get::<Option<String>>(row, "failure_category")?.as_deref(),
        ),
        clean_streak: i64::from(get::<i32>(row, "clean_streak")?),
        fail_streak: flags.fail_streak,
        broken: flags.broken,
        trend,
        last_status: execution_status(&get::<String>(row, "last_status")?)?,
        last_seen_at: timestamp(row, "last_seen_at")?,
        quarantined: get(row, "quarantined")?,
        quarantined_at: optional_timestamp(row, "quarantined_at")?,
        quarantine_reason: get(row, "quarantine_reason")?,
        quarantine_expires_at: optional_timestamp(row, "quarantine_expires_at")?,
        acknowledged_until: optional_timestamp(row, "acknowledged_until")?,
        acknowledge_reason: get(row, "acknowledge_reason")?,
        issue: issue_out(row)?,
        first_seen_at: flags.first_seen_at,
        new: flags.new,
        impacted_runs: get(row, "impacted_runs")?,
        impacted_branches: get(row, "impacted_branches")?,
        time_lost_seconds: get(row, "time_lost_seconds")?,
    })
}

/// Reads one Job row into its response shape.
pub(crate) fn job_out(row: &QueryResult, trend: Option<Trend>) -> Result<JobOut, DbError> {
    let score = score(get(row, "flakiness_score")?, "flakiness_score")?;
    // The tier reads the row's stored flaky state, so a score that drifted back
    // under the Flake threshold still lists as flaky until the state clears.
    let flaky = optional_timestamp(row, "flaky_since")?.is_some();
    let repo: String = get(row, "repo_name")?;
    let provider: String = get(row, "provider")?;
    Ok(JobOut {
        id: id(get(row, "id")?),
        repo,
        provider,
        pipeline: get(row, "pipeline_name")?,
        name: get(row, "name")?,
        flakiness_score: score,
        tier: tier_for(score, flaky),
        confirmed_flake_count: i64::from(get::<i32>(row, "confirmed_flake_count")?),
        clean_streak: i64::from(get::<i32>(row, "clean_streak")?),
        trend,
        last_status: get(row, "last_status")?,
        last_seen_at: timestamp(row, "last_seen_at")?,
        summary: get(row, "summary")?,
        acknowledged_until: optional_timestamp(row, "acknowledged_until")?,
        acknowledge_reason: get(row, "acknowledge_reason")?,
        issue: issue_out(row)?,
        impacted_runs: get(row, "impacted_runs")?,
        impacted_branches: get(row, "impacted_branches")?,
        time_lost_seconds: get(row, "time_lost_seconds")?,
    })
}

/// One entity's row in its own response shape.
pub(crate) enum EntityOut {
    /// A Test, in the Tests leaderboard shape.
    Test(TestOut),
    /// A Job, in the Jobs leaderboard shape.
    Job(JobOut),
}

/// Reads one Test or Job row in the leaderboard shape, impact columns included.
///
/// This is the one home of the one-row statement: the prefix comes from
/// [`row_prefix`] and the id filter is stated here, so a caller gives only the
/// kind and the id. [`locked_entity_row`] is its twin for a write that locks the
/// row first. It answers the raw row — [`entity_out`] maps it — because a write
/// reads the row again after its statement and answers that mapping, so the
/// answer is the stored row and not a copy of it with the new columns applied.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub(crate) async fn entity_row(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    entity_id: i64,
    settings: &ReadSettings,
) -> Result<Option<QueryResult>, DbError> {
    let alias = entity(kind).alias;
    let mut prefix = row_prefix(kind, impact_since(settings), "");
    let id_placeholder = prefix.bind(Value::from(entity_id));
    let (sql, values) = prefix.into_parts();
    one(
        db,
        format!("{sql}WHERE {alias}.id = {id_placeholder}"),
        values,
    )
    .await
}

/// The locked twin of [`entity_row`]: the same row, `FOR UPDATE`, with the three
/// Issue-link columns the link engines read.
///
/// Those columns are aliased `checked_at`, `closed` and `fixed_noted_at`, and the
/// alias text is the descriptor's `locked_select`: the link engines read that
/// state by name from the row this answer maps, so it is part of this row and
/// never a second read.
///
/// It carries the impact columns because the answer a write gives is the
/// leaderboard shape, read after the write: without the lateral the mapped row
/// names unknown columns. Locking stays legal because the lateral is on the
/// target's non-null side.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub(crate) async fn locked_entity_row(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    entity_id: i64,
    settings: &ReadSettings,
) -> Result<Option<QueryResult>, DbError> {
    let alias = entity(kind).alias;
    let mut prefix = row_prefix(kind, impact_since(settings), "");
    let id_placeholder = prefix.bind(Value::from(entity_id));
    let (sql, values) = prefix.into_parts();
    one(
        db,
        format!("{sql}WHERE {alias}.id = {id_placeholder} FOR UPDATE OF {alias}"),
        values,
    )
    .await
}

/// Maps one row of [`entity_row`] or [`locked_entity_row`] into the response
/// shape of `kind`.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] or [`DbError::UnknownExecutionStatus`]
/// for a stored value its mapper rejects.
pub(crate) fn entity_out(
    row: &QueryResult,
    kind: EntityKind,
    settings: &ReadSettings,
) -> Result<EntityOut, DbError> {
    match kind {
        EntityKind::Test => Ok(EntityOut::Test(test_out(row, settings, None)?)),
        EntityKind::Job => Ok(EntityOut::Job(job_out(row, None)?)),
    }
}

#[cfg(test)]
mod tests {
    //! The descriptor's own spellings, without a database.

    use super::{
        EntityKind, IMPACT_COLUMNS, entity, impact_lateral_sql, job_search, row_prefix, test_search,
    };
    use chrono::{DateTime, Utc};
    use sea_orm::Value;

    /// The two `FROM` fields are one join spelled two ways, and the join text
    /// is the single-spaced sentence the statements serve.
    #[test]
    fn the_join_fields_are_one_spelling_with_the_keyword_and_one_without() {
        let tests = entity(EntityKind::Test);
        assert_eq!(
            tests.from,
            "FROM test_cases t JOIN projects p ON p.id = t.project_id \
             JOIN repos r ON r.id = p.repo_id"
        );
        assert!(tests.from.starts_with("FROM test_cases t "));
        assert_eq!(
            tests.tally_from,
            "test_cases t JOIN projects p ON p.id = t.project_id \
             JOIN repos r ON r.id = p.repo_id"
        );
        assert!(tests.tally_from.starts_with("test_cases t"));
        assert!(!tests.tally_from.contains("FROM"));
    }

    /// The Job twin names the Job table, its Pipeline and its Repo.
    #[test]
    fn the_job_arm_names_the_job_table_and_its_parents() {
        let jobs = entity(EntityKind::Job);
        assert_eq!(jobs.table, "jobs");
        assert_eq!(
            jobs.from,
            "FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id \
             JOIN repos r ON r.id = p.repo_id"
        );
        assert_eq!(
            jobs.tally_from,
            "jobs j JOIN pipelines p ON p.id = j.pipeline_id \
             JOIN repos r ON r.id = p.repo_id"
        );
    }

    /// The two descriptors name the scored tables exactly as the migration
    /// creates them, which is what the impact lateral's Job arm interpolates.
    #[test]
    fn each_descriptor_names_its_own_scored_table() {
        assert_eq!(entity(EntityKind::Test).table, "test_cases");
        assert_eq!(entity(EntityKind::Job).table, "jobs");
    }

    /// The names the acknowledge, link and Score-history modules read: the
    /// history tables and owner columns exactly as the migrations create them,
    /// the narrowing column the exact-match lookups bind, and the one per-target
    /// rule the link engine answers from the descriptor.
    #[test]
    fn each_descriptor_names_its_history_table_owner_and_provider_rule() {
        assert_eq!(entity(EntityKind::Test).history_table, "test_score_history");
        assert_eq!(entity(EntityKind::Job).history_table, "job_score_history");
        assert_eq!(entity(EntityKind::Test).owner_column, "test_case_id");
        assert_eq!(entity(EntityKind::Job).owner_column, "job_id");
        assert_eq!(entity(EntityKind::Test).lookup_column, "t.classname");
        assert_eq!(entity(EntityKind::Job).lookup_column, "p.name");
        assert!(entity(EntityKind::Job).provider_only);
        assert!(!entity(EntityKind::Test).provider_only);
    }

    /// The per-decision column sets: quarantine's four columns belong to Tests
    /// only, so a Job states none and the shared write has nothing to build for
    /// it; the acknowledge pair is the two columns each statement binds, in the
    /// order the decision binds them.
    #[test]
    fn a_job_states_no_quarantine_columns() {
        const QUARANTINE_COLUMNS: &[&str] = &[
            "quarantined",
            "quarantined_at",
            "quarantine_reason",
            "quarantine_expires_at",
        ];
        const ACKNOWLEDGE_COLUMNS: &[&str] = &["acknowledged_until", "acknowledge_reason"];
        assert_eq!(
            entity(EntityKind::Test).quarantine,
            Some(QUARANTINE_COLUMNS)
        );
        assert_eq!(entity(EntityKind::Job).quarantine, None);
        for kind in [EntityKind::Test, EntityKind::Job] {
            assert_eq!(entity(kind).acknowledge, ACKNOWLEDGE_COLUMNS);
        }
    }

    /// The impact lateral carries its window's start as a bind, in both arms, so
    /// no statement that joins it spells an instant as text.
    #[test]
    fn the_impact_lateral_binds_its_cut_off_instant() {
        let since = DateTime::parse_from_rfc3339("2026-07-21T00:00:00Z")
            .expect("a fixed instant")
            .with_timezone(&Utc);
        let jobs = impact_lateral_sql(EntityKind::Job, since);
        assert!(
            jobs.sql().contains("job_executions.created_at > $1"),
            "{}",
            jobs.sql()
        );
        assert_eq!(
            jobs.values(),
            [Value::from(since)].as_slice(),
            "the cut-off instant is the lateral's one bind"
        );
        let tests = impact_lateral_sql(EntityKind::Test, since);
        assert!(
            tests.sql().contains("e2.created_at > $1"),
            "{}",
            tests.sql()
        );
        assert_eq!(tests.values(), [Value::from(since)].as_slice());
    }

    /// The row prefix is the descriptor's own parts in order — its `SELECT` list,
    /// the caller's extra columns, the impact columns, the join, the lateral — and
    /// ends in one space so a caller appends `WHERE …`.
    #[test]
    fn the_row_prefix_joins_the_descriptor_parts_and_ends_in_one_space() {
        let since = DateTime::parse_from_rfc3339("2026-07-21T00:00:00Z")
            .expect("a fixed instant")
            .with_timezone(&Utc);
        for kind in [EntityKind::Test, EntityKind::Job] {
            let descriptor = entity(kind);
            let extra = ", p.root AS project_root";
            let prefix = row_prefix(kind, since, extra);
            let sql = prefix.sql();
            assert!(
                sql.starts_with(descriptor.select),
                "the prefix starts with the descriptor's select: {sql}"
            );
            let extra_at = sql
                .find(extra)
                .expect("the extra columns are in the select list");
            let impact_at = sql.find(IMPACT_COLUMNS).expect("the impact columns follow");
            let from_at = sql.find(descriptor.from).expect("then comes the join");
            assert!(
                extra_at < impact_at,
                "the caller's columns come before the impact columns: {sql}"
            );
            assert!(
                impact_at < from_at,
                "the impact columns come before the join: {sql}"
            );
            assert!(
                sql.contains(" LEFT JOIN LATERAL "),
                "the lateral is embedded, not named: {sql}"
            );
            assert!(
                sql.ends_with(" AS impact ON true "),
                "the prefix ends with the embedded lateral's closing: {sql}"
            );
            assert!(
                !sql.ends_with("  "),
                "the prefix ends with exactly one space: {sql}"
            );
            assert_eq!(
                prefix.values(),
                [Value::from(since)].as_slice(),
                "the window start is the prefix's only bind"
            );
        }
    }

    /// A caller that binds its id into the prefix continues the numbering, and the
    /// values come back in placeholder order: the window instant, then the id.
    #[test]
    fn a_caller_binding_the_id_continues_the_prefix_numbering() {
        let since = DateTime::parse_from_rfc3339("2026-07-21T00:00:00Z")
            .expect("a fixed instant")
            .with_timezone(&Utc);
        let mut prefix = row_prefix(EntityKind::Test, since, "");
        let id_placeholder = prefix.bind(Value::from(7_i64));
        assert_eq!(id_placeholder, "$2");
        let (sql, values) = prefix.into_parts();
        let statement = format!("{sql}WHERE t.id = {id_placeholder}");
        assert!(
            statement.ends_with("WHERE t.id = $2"),
            "the id filter the caller appends names the placeholder the bind answered: \
            {statement}"
        );
        assert_eq!(
            values,
            [Value::from(since), Value::from(7_i64)].as_slice(),
            "the window instant comes first, the id second"
        );
    }

    /// The search condition carries its own pattern bind, repeating it in every arm
    /// it filters, so a caller embeds the fragment instead of naming a placeholder.
    #[test]
    fn the_search_fragments_bind_their_own_pattern() {
        let tests = test_search("a%b");
        assert_eq!(
            tests.sql(),
            "(t.name ILIKE $1 ESCAPE '\\' \
             OR t.classname ILIKE $1 ESCAPE '\\' \
             OR t.file ILIKE $1 ESCAPE '\\')",
            "the three arms name the one placeholder the fragment holds"
        );
        assert_eq!(
            tests.values(),
            [Value::from("%a\\%b%")].as_slice(),
            "the wildcards are escaped and the pattern is wrapped once"
        );
        let jobs = job_search("a\\b");
        assert_eq!(
            jobs.sql(),
            "(j.name ILIKE $1 ESCAPE '\\' OR p.name ILIKE $1 ESCAPE '\\')",
            "the Job arms name the same single placeholder"
        );
        assert_eq!(
            jobs.values(),
            [Value::from("%a\\\\b%")].as_slice(),
            "a backslash in the text is escaped too"
        );
    }
}
