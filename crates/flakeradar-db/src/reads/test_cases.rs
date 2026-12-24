//! The Test reads the routes and the MCP tools serve: one Test's detail page,
//! its Job links and newest failure, the substring search, and the exact-name
//! lookup. The search and the lookup are stated for whichever entity the caller
//! names, so the Job reads in the sibling `jobs` module share them.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;

use flakeradar_core::{
    dto::ExecutionOut, dto::HistoryOut, dto::LocationOut, dto::TestJobLinkOut, dto::TestOut,
    helpers::LocationRef, helpers::repo_path, helpers::source_link, helpers::trend_for,
    model::EntityKind,
};
use sea_orm::{ConnectionTrait, QueryResult, Value};

use crate::entity::{entity, impact_since, row_prefix, test_out};
use crate::error::DbError;
use crate::score_history;
use crate::sql::{Binds, get, id, one, rows, score};
use crate::trackers::{self, RepoSourceForge};

use super::board::{read_items, score_order};
use super::{
    EXECUTION_WITH_RUN, ReadSettings, Scope, apply_access, apply_scope, execution_out, score_point,
};

/// One Test's detail page.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "get test", skip_all, fields(db.operation.name = "get test"))]
pub async fn get_test(
    db: &impl ConnectionTrait,
    query_scope: &Scope,
    test_id: i64,
    settings: &ReadSettings,
    executions_limit: i64,
) -> Result<Option<HistoryOut>, DbError> {
    let Some(row) = test_row(db, query_scope, test_id, settings).await? else {
        return Ok(None);
    };
    let stored_id: i32 = get(&row, "id")?;
    let today = settings.today();
    let past = score_history::past_scores(db, EntityKind::Test, &[stored_id], today).await?;
    let score = score(get(&row, "flakiness_score")?, "flakiness_score")?;
    let test = test_out(
        &row,
        settings,
        trend_for(score.as_f64(), past.get(&stored_id).copied()),
    )?;

    let (executions, ci_job_ids) = executions_out(db, stored_id, executions_limit).await?;
    // The stored name arrived normalized at intake, so a refusal here means the
    // row holds a name this version never wrote.
    let link_scope = Scope::for_repo(Some(test.repo.clone()))
        .map_err(|error| DbError::UnusableStoredValue {
            column: "name",
            what: "a lowercase Repo path",
            detail: error.to_string(),
        })?
        .with_access(query_scope.access().clone());
    let jobs = test_job_links(db, &link_scope, &ci_job_ids).await?;

    let (last_failing_sha, last_failing_branch) = last_failing(db, stored_id).await?;

    let root: String = get(&row, "project_root")?;
    let location = location_out(db, &test, &root, last_failing_sha.as_deref()).await?;

    let history = score_history::window_rows(db, EntityKind::Test, stored_id, today).await?;
    Ok(Some(HistoryOut {
        test,
        location,
        last_failing_sha,
        last_failing_branch,
        executions,
        jobs,
        score_history: history.iter().map(score_point).collect(),
    }))
}

/// The Test's header row: the shared entity columns plus its Repo's `root`.
async fn test_row(
    db: &impl ConnectionTrait,
    scope: &Scope,
    test_id: i64,
    settings: &ReadSettings,
) -> Result<Option<QueryResult>, DbError> {
    let mut conditions = Binds::new();
    apply_access(scope.access(), "r.name", &mut conditions);
    let id_placeholder = conditions.bind(Value::from(test_id));
    conditions.raw(format!("t.id = {id_placeholder}"));
    let mut prefix = row_prefix(
        EntityKind::Test,
        impact_since(settings),
        ", p.root AS project_root",
    );
    let filter = prefix.embed(conditions.into_fragment());
    let (sql, values) = prefix.into_parts();
    one(db, format!("{sql}{filter}"), values).await
}

/// The newest Executions of one Test and the `ci_job_id`s they ran under.
async fn executions_out(
    db: &impl ConnectionTrait,
    test_id: i32,
    limit: i64,
) -> Result<(Vec<ExecutionOut>, BTreeSet<String>), DbError> {
    let exec_sql = format!(
        "{EXECUTION_WITH_RUN} \
         WHERE e.test_case_id = $1 ORDER BY e.id DESC LIMIT $2"
    );
    let execution_rows = rows(db, exec_sql, vec![Value::from(test_id), Value::from(limit)]).await?;
    let mut executions = Vec::with_capacity(execution_rows.len());
    let mut ci_job_ids: BTreeSet<String> = BTreeSet::new();
    for execution in &execution_rows {
        if let Some(ci_job_id) = get::<Option<String>>(execution, "ci_job_id")?
            && !ci_job_id.is_empty()
        {
            let _ = ci_job_ids.insert(ci_job_id);
        }
        executions.push(execution_out(execution)?);
    }
    Ok((executions, ci_job_ids))
}

/// The newest failing Execution's commit SHA and branch, in that order.
async fn last_failing(
    db: &impl ConnectionTrait,
    test_id: i32,
) -> Result<(Option<String>, Option<String>), DbError> {
    let failing_sql = "SELECT r.commit_sha, r.branch \
         FROM test_executions e JOIN test_runs r ON r.id = e.test_run_id \
        WHERE e.test_case_id = $1 AND e.status IN ('failed', 'error') \
        ORDER BY e.id DESC LIMIT 1";
    let failing = one(db, failing_sql, vec![Value::from(test_id)]).await?;
    Ok(match failing {
        Some(row) => (
            Some(get::<String>(&row, "commit_sha")?),
            Some(get::<String>(&row, "branch")?),
        ),
        None => (None, None),
    })
}

/// The Test's file in the Repo, with the source link to the last failing commit.
///
/// The source Forge is read only when a file and a failing commit both exist,
/// because no other Location carries a link.
async fn location_out(
    db: &impl ConnectionTrait,
    test: &TestOut,
    root: &str,
    last_failing_sha: Option<&str>,
) -> Result<Option<LocationOut>, DbError> {
    let Some(file) = test.file.as_deref().filter(|file| !file.is_empty()) else {
        return Ok(None);
    };
    let url = match last_failing_sha {
        Some(sha) => {
            let source_forge = source_forge_for_location(db, &test.repo).await?;
            source_forge.and_then(|forge| {
                source_link(
                    forge.kind,
                    &forge.base,
                    &LocationRef {
                        repo: &test.repo,
                        commit_sha: sha,
                        project_root: root,
                        file,
                        line: test.line,
                    },
                )
            })
        }
        None => None,
    };
    Ok(Some(LocationOut {
        path: repo_path(root, file),
        line: test.line,
        url,
    }))
}

/// The Repo's source Forge, or `None` with a warning when the stored rows are unusable.
///
/// A downgrade can leave a Tracker kind this version does not know. Issue filing
/// logs the same refusal and files without a link, so a Test read answers the
/// Test without a link too.
async fn source_forge_for_location(
    db: &impl ConnectionTrait,
    repo: &str,
) -> Result<Option<RepoSourceForge>, DbError> {
    match trackers::source_forge_for_repo(db, repo).await {
        Ok(forge) => Ok(forge),
        Err(error) => {
            tracing::warn!(
                name: "reads.test.source_forge_unreadable",
                error = %error,
                repo = %repo,
                "Test detail could not read the Repo's source Forge",
            );
            Ok(None)
        }
    }
}

/// The distinct Jobs whose executions share a `ci_job_id` with these Runs, in this Repo.
///
/// A Job reaches its Repo through its Pipeline, so only the scope's Repo names
/// anything here, and this statement keeps its own `ro` alias rather than the
/// descriptor's: its `p` is the pipelines table.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "test job links", skip_all, fields(db.operation.name = "test job links"))]
pub async fn test_job_links(
    db: &impl ConnectionTrait,
    scope: &Scope,
    ci_job_ids: &BTreeSet<String>,
) -> Result<Vec<TestJobLinkOut>, DbError> {
    let Some(repo) = scope.repo() else {
        return Ok(Vec::new());
    };
    if ci_job_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut binds = Binds::new();
    apply_access(scope.access(), "ro.name", &mut binds);
    binds.eq("ro.name", Value::from(repo.to_owned()));
    let placeholders: Vec<String> = ci_job_ids
        .iter()
        .map(|ci_job_id| binds.bind(Value::from(ci_job_id.clone())))
        .collect();
    binds.raw(format!("e.ci_job_id IN ({})", placeholders.join(", ")));
    let sql = format!(
        "SELECT DISTINCT j.id AS job_id, p.name AS pipeline, j.name AS name \
           FROM job_executions e \
           JOIN jobs j ON j.id = e.job_id \
           JOIN pipelines p ON p.id = j.pipeline_id \
           JOIN repos ro ON ro.id = p.repo_id{} \
          ORDER BY j.name, j.id",
        binds.suffix()
    );
    let mut links = Vec::new();
    for row in rows(db, sql, binds.into_values()).await? {
        links.push(TestJobLinkOut {
            job_id: id(get(&row, "job_id")?),
            pipeline: get(&row, "pipeline")?,
            name: get(&row, "name")?,
        });
    }
    Ok(links)
}

/// The newest failing Execution of one Test, in the Execution shape.
///
/// This read is not built from the descriptor: `Entity` carries no join to
/// `job_executions`, so the statement keeps the
/// hand-written `EXECUTION_WITH_RUN` that brings the Execution and its Run in
/// one row.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "latest failure", skip_all, fields(db.operation.name = "latest failure"))]
pub async fn latest_failure(
    db: &impl ConnectionTrait,
    scope: &Scope,
    test_id: i64,
) -> Result<Option<ExecutionOut>, DbError> {
    let mut binds = Binds::new();
    apply_access(scope.access(), "ro.name", &mut binds);
    let id_placeholder = binds.bind(Value::from(test_id));
    binds.raw(format!(
        "e.test_case_id = {id_placeholder} AND e.status IN ('failed', 'error')"
    ));
    let sql = format!(
        "{EXECUTION_WITH_RUN} \
         JOIN projects p ON p.id = r.project_id \
         JOIN repos ro ON ro.id = p.repo_id{} \
         ORDER BY e.id DESC LIMIT 1",
        binds.suffix()
    );
    let Some(row) = one(db, sql, binds.into_values()).await? else {
        return Ok(None);
    };
    Ok(Some(execution_out(&row)?))
}

/// One search, stated for whichever entity the caller names: the literal substring
/// condition, the scope, the limit and the worst-first order.
///
/// A `None` scope component narrows nothing, so a search with no Repo lists every
/// Repo and one with no Project lists the whole Repo — the rule [`apply_scope`]
/// applies to a [`Scope`] through the entity's descriptor. The prefix arrives last,
/// so the impact window's bind lands after the filters' and [`Binds::suffix`] keeps
/// its own numbering.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub(super) async fn search(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    scope: &Scope,
    query: &str,
    settings: &ReadSettings,
    limit: i64,
) -> Result<Vec<QueryResult>, DbError> {
    let mut binds = Binds::new();
    binds.condition((entity(kind).search)(query));
    apply_scope(scope, entity(kind), &mut binds);
    let limit_placeholder = binds.bind(Value::from(limit));
    let prefix = binds.embed(row_prefix(kind, impact_since(settings), ""));
    let order = score_order();
    let sql = format!(
        "{prefix}{} ORDER BY {order} LIMIT {limit_placeholder}",
        binds.suffix().trim_start()
    );
    rows(db, sql, binds.into_values()).await
}

/// Case-insensitive literal substring over a Test's name, classname and file; worst first.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "search tests", skip_all, fields(db.operation.name = "search tests"))]
pub async fn search_tests(
    db: &impl ConnectionTrait,
    scope: &Scope,
    query: &str,
    settings: &ReadSettings,
    limit: i64,
) -> Result<Vec<TestOut>, DbError> {
    let rows = search(db, EntityKind::Test, scope, query, settings, limit).await?;
    read_items(db, EntityKind::Test, &rows, settings, |row, trend| {
        test_out(row, settings, trend)
    })
    .await
}

/// The exact-match lookup both entity wrappers share: the scope, the owner
/// table when the entity has one, the name, and the narrowing column the
/// descriptor names. `Binds` mints every placeholder, in this order.
pub(super) async fn find_ids(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    scope: &Scope,
    name: &str,
    optional: Option<&str>,
) -> Result<Vec<i64>, DbError> {
    let descriptor = entity(kind);
    let alias = descriptor.alias;
    let name_column = format!("{alias}.name");
    let mut binds = Binds::new();
    apply_scope(scope, descriptor, &mut binds);
    binds.eq(name_column.as_str(), Value::from(name.to_owned()));
    if let Some(optional) = optional {
        binds.eq(descriptor.lookup_column, Value::from(optional.to_owned()));
    }
    let sql = format!(
        "SELECT {alias}.id {}{} ORDER BY {alias}.id",
        descriptor.from,
        binds.suffix()
    );
    let mut found = Vec::new();
    for row in rows(db, sql, binds.into_values()).await? {
        found.push(id(get::<i32>(&row, "id")?));
    }
    Ok(found)
}

/// Exact-match lookup of a Test by name, and optionally classname.
///
/// The scope names the rows the lookup reads; every caller's scope names a Repo,
/// which is what makes a Test's name resolvable.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "find test ids", skip_all, fields(db.operation.name = "find test ids"))]
pub async fn find_test_ids(
    db: &impl ConnectionTrait,
    scope: &Scope,
    name: &str,
    classname: Option<&str>,
) -> Result<Vec<i64>, DbError> {
    find_ids(db, EntityKind::Test, scope, name, classname).await
}
