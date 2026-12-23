//! The Audit log: write entries, daily read counts and retention pruning.
//!
//! A write's entry is inserted in the same transaction as the change it records,
//! so a change whose entry cannot be written rolls back. A read count is best
//! effort and never fails the read it counts.

// Rust guideline compliant 2026-07-21

use chrono::{DateTime, NaiveDate, Utc};
use flakeradar_core::auth::{AuditEventOut, AuditOutcome, AuditReadCountOut, Caller, CallerKind};
use flakeradar_core::identity::normalize_repo;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{ConnectionTrait, DbBackend, Statement, Value};
use serde_json::Value as JsonValue;

use crate::error::DbError;
use crate::sql::{Binds, bigint_array, get, required_one, rows, timestamp};

/// The Caller facts an Audit entry names.
///
/// An entry reads these alone, so a path that holds a Caller for a later entry
/// keeps this and never the Caller's Access or Scope: an entry cannot use them,
/// and a decision that found such a copy must not find an Access it never had.
#[derive(Debug, Clone)]
pub struct AuditCaller {
    /// What kind of Caller acted.
    pub kind: CallerKind,
    /// The User's or token's id, when the Caller is one.
    pub id: Option<i64>,
    /// The User's or token's name, or empty for a request that proved nothing.
    pub name: String,
    /// The MCP client's name, when the Caller is one.
    pub client_name: Option<String>,
    /// The API token secret's id, when the Caller is a token.
    pub secret_id: Option<i64>,
}

impl<'a> From<&'a Caller> for AuditCaller {
    fn from(caller: &'a Caller) -> Self {
        Self {
            kind: caller.kind,
            id: caller.id,
            name: caller.name.clone(),
            client_name: caller.client_name.clone(),
            secret_id: caller.secret_id,
        }
    }
}

/// One audited write's facts, all safe to store in the Audit log.
///
/// `C` is the Caller the entry names: the `&Caller` that acted, or an
/// [`AuditCaller`] a path kept for a later entry.
#[derive(Debug)]
pub struct AuditRecord<'a, C = &'a Caller> {
    /// The Caller that acted.
    pub caller: C,
    /// The client's IP address, when known.
    pub ip: Option<&'a str>,
    /// The action name, such as `token.create`.
    pub action: &'a str,
    /// The Repo the action named, when it named one.
    pub repo: Option<&'a str>,
    /// The target id or name, when the action had one.
    pub target: Option<&'a str>,
    /// Whether the action succeeded, was refused or failed.
    pub outcome: AuditOutcome,
    /// Extra structured facts that hold no secret.
    pub detail: Option<JsonValue>,
    /// When the action happened.
    pub at: DateTimeWithTimeZone,
}

/// Inserts one Audit log entry on `db`, usually the caller's transaction.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the insert fails.
pub async fn record<C>(db: &impl ConnectionTrait, entry: AuditRecord<'_, C>) -> Result<(), DbError>
where
    C: Into<AuditCaller>,
{
    let _ = record_returning_id(db, entry).await?;
    Ok(())
}

/// [`record`], answering the new entry's id.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the insert fails.
pub async fn record_returning_id<C>(
    db: &impl ConnectionTrait,
    entry: AuditRecord<'_, C>,
) -> Result<i64, DbError>
where
    C: Into<AuditCaller>,
{
    let AuditRecord {
        caller,
        ip,
        action,
        repo,
        target,
        outcome,
        detail,
        at,
    } = entry;
    let caller = caller.into();
    let statement = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO audit_events \
         (at, caller_kind, caller_id, caller_name, client_name, secret_id, action, repo, target, outcome, ip, detail) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) RETURNING id",
        vec![
            Value::from(at),
            Value::from(caller.kind.as_str().to_owned()),
            caller.id.map_or(Value::BigInt(None), Value::from),
            Value::from(caller.name),
            caller.client_name.map_or(Value::String(None), Value::from),
            caller.secret_id.map_or(Value::BigInt(None), Value::from),
            Value::from(action.to_owned()),
            repo.map_or(Value::String(None), |s| Value::from(s.to_owned())),
            target.map_or(Value::String(None), |s| Value::from(s.to_owned())),
            Value::from(outcome.as_str().to_owned()),
            ip.map_or(Value::String(None), |s| Value::from(s.to_owned())),
            Value::Json(detail.map(Box::new)),
        ],
    );
    let row = db.query_one_raw(statement).await?.ok_or_else(|| {
        DbError::Database(sea_orm::DbErr::RecordNotFound(
            "the Audit entry answered no id".to_owned(),
        ))
    })?;
    get(&row, "id")
}

/// Adds `count` to the refusals an entry stands for besides its own.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the update fails.
pub async fn add_suppressed(
    db: &impl ConnectionTrait,
    entry: i64,
    count: i64,
) -> Result<(), DbError> {
    add_suppressed_many(db, &[(entry, count)]).await
}

/// Adds each entry's count to its suppressed total in one statement.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the update fails.
pub async fn add_suppressed_many(
    db: &impl ConnectionTrait,
    counts: &[(i64, i64)],
) -> Result<(), DbError> {
    if counts.is_empty() {
        return Ok(());
    }
    let entries: Vec<i64> = counts.iter().map(|(entry, _)| *entry).collect();
    let adds: Vec<i64> = counts.iter().map(|(_, count)| *count).collect();
    let statement = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE audit_events AS a SET detail = jsonb_set(a.detail, '{suppressed}', \
                to_jsonb((a.detail->>'suppressed')::bigint + s.add)) \
           FROM (SELECT unnest($1::bigint[]) AS id, unnest($2::bigint[]) AS add) AS s \
          WHERE a.id = s.id",
        vec![bigint_array(&entries), bigint_array(&adds)],
    );
    db.execute_raw(statement).await?;
    Ok(())
}

/// Records a denied request without failing the response that is already going
/// to be refused.
pub async fn record_denied(
    db: &impl ConnectionTrait,
    caller: &Caller,
    ip: Option<&str>,
    action: &str,
    repo: Option<&str>,
    target: Option<&str>,
    at: DateTimeWithTimeZone,
) {
    let result = record(
        db,
        AuditRecord {
            caller,
            ip,
            action,
            repo,
            target,
            outcome: AuditOutcome::Denied,
            detail: None,
            at,
        },
    )
    .await;
    if let Err(error) = result {
        tracing::warn!(
            name: "audit.record_denied.failed",
            error = %error,
            action,
            "writing a denied Audit entry failed; the refusal still stands",
        );
    }
}

/// The stored name of the Repo a read named, when the Caller may see it.
async fn counted_repo(
    db: &impl ConnectionTrait,
    caller: &Caller,
    named: &str,
) -> Result<Option<String>, DbError> {
    let Ok(name) = normalize_repo(named) else {
        return Ok(None);
    };
    if !caller.scope.contains(&name) {
        return Ok(None);
    }
    let found = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT name FROM repos WHERE name = $1",
            vec![Value::from(name)],
        ))
        .await?;
    found.map(|row| get(&row, "name")).transpose()
}

/// The kind of row a by-id denial or lookup names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A Test.
    Test,
    /// A Job.
    Job,
    /// A Report.
    Report,
}

impl Target {
    /// The Audit `target` value this row is written under.
    ///
    /// Tests and Jobs carry their kind prefix, matching successful link entries;
    /// a Report uses its bare id.
    #[must_use]
    pub fn audit_target(self, id: i64) -> String {
        match self {
            Self::Test => format!("test:{id}"),
            Self::Job => format!("job:{id}"),
            Self::Report => id.to_string(),
        }
    }
}

impl From<flakeradar_core::model::EntityKind> for Target {
    fn from(kind: flakeradar_core::model::EntityKind) -> Self {
        match kind {
            flakeradar_core::model::EntityKind::Test => Self::Test,
            flakeradar_core::model::EntityKind::Job => Self::Job,
        }
    }
}

/// The Repo a Test, Job or Report belongs to, when it exists.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn target_repo_of(
    db: &impl ConnectionTrait,
    target: Target,
    id: i64,
) -> Result<Option<String>, DbError> {
    let sql = match target {
        Target::Test => {
            "SELECT r.name FROM test_cases t JOIN projects p ON p.id = t.project_id \
             JOIN repos r ON r.id = p.repo_id WHERE t.id = $1"
        }
        Target::Job => {
            "SELECT r.name FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id \
             JOIN repos r ON r.id = p.repo_id WHERE j.id = $1"
        }
        Target::Report => {
            "SELECT r.name FROM reports JOIN repos r ON r.id = reports.repo_id \
             WHERE reports.id = $1"
        }
    };
    let found = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            vec![Value::from(id)],
        ))
        .await?;
    found.map(|row| get(&row, "name")).transpose()
}

/// The Repo a Test or a Job belongs to, when it exists.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails.
pub async fn target_repo(
    db: &impl ConnectionTrait,
    job: bool,
    id: i64,
) -> Result<Option<String>, DbError> {
    target_repo_of(db, if job { Target::Job } else { Target::Test }, id).await
}

/// Adds one to the day's read count for a Caller, Repo and action.
///
/// The count goes under the Repo's stored name. A read that names a Repo which is
/// unknown, or outside the Caller's Scope, is not counted.
///
/// A failed count is logged and never fails the read it counts.
pub async fn record_read(
    db: &impl ConnectionTrait,
    caller: &Caller,
    repo: Option<&str>,
    action: &str,
    now: DateTimeWithTimeZone,
) {
    let result = async {
        let stored = match repo {
            Some(named) => match counted_repo(db, caller, named).await? {
                Some(stored) => Some(stored),
                None => return Ok(()),
            },
            None => None,
        };
        upsert_read_count(db, caller, stored.as_deref(), action, now).await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(
            name: "audit.read_count.failed",
            error = %error,
            action,
            "counting a read failed; the read still answers",
        );
    }
}

/// Adds one to the read count of a known Caller and `now`.
pub(crate) async fn upsert_read_count(
    db: &impl ConnectionTrait,
    caller: &Caller,
    repo: Option<&str>,
    action: &str,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let day: NaiveDate = now.date_naive();
    let statement = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO audit_read_counts \
         (day, caller_kind, caller_id, caller_name, client_name, secret_id, repo, action, count) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 1) \
         ON CONFLICT ON CONSTRAINT uq_audit_read_counts DO UPDATE \
         SET count = audit_read_counts.count + 1",
        vec![
            Value::from(day),
            Value::from(caller.kind.as_str().to_owned()),
            caller.id.map_or(Value::BigInt(None), Value::from),
            Value::from(caller.name.clone()),
            caller
                .client_name
                .clone()
                .map_or(Value::String(None), Value::from),
            caller.secret_id.map_or(Value::BigInt(None), Value::from),
            repo.map_or(Value::String(None), |s| Value::from(s.to_owned())),
            Value::from(action.to_owned()),
        ],
    );
    db.execute_raw(statement).await?;
    Ok(())
}

/// The filters an Audit or read-count listing takes.
#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    /// Only entries from this kind of Caller.
    pub caller_kind: Option<CallerKind>,
    /// Only entries by this User or token id.
    pub caller_id: Option<i64>,
    /// Only entries naming this Repo.
    pub repo: Option<String>,
    /// Only entries for this action.
    pub action: Option<String>,
    /// Only entries with this outcome.
    pub outcome: Option<AuditOutcome>,
    /// Only entries at or after this instant.
    pub from: Option<DateTime<Utc>>,
    /// Only entries at or before this instant.
    pub to: Option<DateTime<Utc>>,
}

/// The SQL conditions one [`AuditFilter`] adds over the `audit_events` columns.
fn event_conditions(filter: &AuditFilter, binds: &mut Binds) {
    if let Some(kind) = filter.caller_kind {
        binds.eq("caller_kind", Value::from(kind.as_str().to_owned()));
    }
    if let Some(caller_id) = filter.caller_id {
        binds.eq("caller_id", Value::from(caller_id));
    }
    if let Some(repo) = &filter.repo {
        binds.eq("repo", Value::from(repo.clone()));
    }
    if let Some(action) = &filter.action {
        binds.eq("action", Value::from(action.clone()));
    }
    if let Some(outcome) = filter.outcome {
        binds.eq("outcome", Value::from(outcome.as_str().to_owned()));
    }
    if let Some(from) = filter.from {
        let placeholder = binds.bind(Value::from(from));
        binds.raw(format!("at >= {placeholder}"));
    }
    if let Some(to) = filter.to {
        let placeholder = binds.bind(Value::from(to));
        binds.raw(format!("at <= {placeholder}"));
    }
}

/// Lists Audit entries, newest first, with the matching total.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails or a row holds a
/// spelling this version does not recognise.
pub async fn list_events(
    db: &impl ConnectionTrait,
    filter: &AuditFilter,
    limit: i64,
    offset: i64,
) -> Result<(Vec<AuditEventOut>, i64), DbError> {
    let mut count_binds = Binds::new();
    event_conditions(filter, &mut count_binds);
    let count_sql = format!(
        "SELECT count(*) AS total FROM audit_events{}",
        count_binds.suffix()
    );
    let row = required_one(db, count_sql, count_binds.into_values(), "Audit count").await?;
    let total: i64 = get(&row, "total")?;
    let mut binds = Binds::new();
    event_conditions(filter, &mut binds);
    let limit_placeholder = binds.bind(Value::from(limit));
    let offset_placeholder = binds.bind(Value::from(offset));
    let sql = format!(
        "SELECT id, at, caller_kind, caller_id, caller_name, client_name, secret_id, \
                action, repo, target, outcome, ip, detail \
           FROM audit_events{} ORDER BY at DESC, id DESC \
          LIMIT {limit_placeholder} OFFSET {offset_placeholder}",
        binds.suffix()
    );
    let mut items = Vec::new();
    for row in rows(db, sql, binds.into_values()).await? {
        items.push(event_out(&row)?);
    }
    Ok((items, total))
}

/// Lists one keyset page of Audit entries, newest first, without a count.
///
/// `after` is the last `(at, id)` of the previous page. The CSV export streams
/// pages of this query so it never materialises the whole result.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails or a row holds a
/// spelling this version does not recognise.
pub async fn list_events_batch(
    db: &impl ConnectionTrait,
    filter: &AuditFilter,
    after: Option<(DateTime<Utc>, i64)>,
    limit: i64,
) -> Result<Vec<AuditEventOut>, DbError> {
    let mut binds = Binds::new();
    event_conditions(filter, &mut binds);
    if let Some((at, id)) = after {
        let at_placeholder = binds.bind(Value::from(at.fixed_offset()));
        let id_placeholder = binds.bind(Value::from(id));
        binds.raw(format!("(at, id) < ({at_placeholder}, {id_placeholder})"));
    }
    let limit_placeholder = binds.bind(Value::from(limit));
    let sql = format!(
        "SELECT id, at, caller_kind, caller_id, caller_name, client_name, secret_id, \
                action, repo, target, outcome, ip, detail \
           FROM audit_events{} ORDER BY at DESC, id DESC \
          LIMIT {limit_placeholder}",
        binds.suffix()
    );
    let mut items = Vec::new();
    for row in rows(db, sql, binds.into_values()).await? {
        items.push(event_out(&row)?);
    }
    Ok(items)
}

/// One stored Audit row as its response shape.
pub(crate) fn event_out(row: &sea_orm::QueryResult) -> Result<AuditEventOut, DbError> {
    let kind_text: String = get(row, "caller_kind")?;
    let outcome_text: String = get(row, "outcome")?;
    Ok(AuditEventOut {
        id: get::<i64>(row, "id")?,
        at: timestamp(row, "at")?,
        caller_kind: CallerKind::from_wire(&kind_text).ok_or_else(|| {
            DbError::UnusableStoredValue {
                column: "caller_kind",
                what: "a known Caller kind",
                detail: format!("got '{kind_text}'"),
            }
        })?,
        caller_id: get(row, "caller_id")?,
        caller_name: get(row, "caller_name")?,
        client_name: get(row, "client_name")?,
        secret_id: get(row, "secret_id")?,
        action: get(row, "action")?,
        repo: get(row, "repo")?,
        target: get(row, "target")?,
        outcome: AuditOutcome::from_wire(&outcome_text).ok_or_else(|| {
            DbError::UnusableStoredValue {
                column: "outcome",
                what: "one of ok, denied or failed",
                detail: format!("got '{outcome_text}'"),
            }
        })?,
        ip: get(row, "ip")?,
        detail: get(row, "detail")?,
    })
}

/// The SQL conditions one [`AuditFilter`] adds over the read-count columns.
fn read_conditions(filter: &AuditFilter, binds: &mut Binds) {
    if let Some(kind) = filter.caller_kind {
        binds.eq("caller_kind", Value::from(kind.as_str().to_owned()));
    }
    if let Some(caller_id) = filter.caller_id {
        binds.eq("caller_id", Value::from(caller_id));
    }
    if let Some(repo) = &filter.repo {
        binds.eq("repo", Value::from(repo.clone()));
    }
    if let Some(action) = &filter.action {
        binds.eq("action", Value::from(action.clone()));
    }
    if let Some(from) = filter.from {
        let placeholder = binds.bind(Value::from(from.date_naive()));
        binds.raw(format!("day >= {placeholder}"));
    }
    if let Some(to) = filter.to {
        let placeholder = binds.bind(Value::from(to.date_naive()));
        binds.raw(format!("day <= {placeholder}"));
    }
}

/// Lists daily read counts, newest day first, with the matching total.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails or a row holds a
/// spelling this version does not recognise.
pub async fn list_reads(
    db: &impl ConnectionTrait,
    filter: &AuditFilter,
    limit: i64,
    offset: i64,
) -> Result<(Vec<AuditReadCountOut>, i64), DbError> {
    let mut count_binds = Binds::new();
    read_conditions(filter, &mut count_binds);
    let count_sql = format!(
        "SELECT count(*) AS total FROM audit_read_counts{}",
        count_binds.suffix()
    );
    let row = required_one(db, count_sql, count_binds.into_values(), "Audit count").await?;
    let total: i64 = get(&row, "total")?;
    let mut binds = Binds::new();
    read_conditions(filter, &mut binds);
    let limit_placeholder = binds.bind(Value::from(limit));
    let offset_placeholder = binds.bind(Value::from(offset));
    let sql = format!(
        "SELECT day, caller_kind, caller_id, caller_name, client_name, secret_id, \
                repo, action, count \
           FROM audit_read_counts{} ORDER BY day DESC, action, caller_name, repo NULLS FIRST \
          LIMIT {limit_placeholder} OFFSET {offset_placeholder}",
        binds.suffix()
    );
    let mut items = Vec::new();
    for row in rows(db, sql, binds.into_values()).await? {
        let kind_text: String = get(&row, "caller_kind")?;
        items.push(AuditReadCountOut {
            day: get(&row, "day")?,
            caller_kind: CallerKind::from_wire(&kind_text).ok_or_else(|| {
                DbError::UnusableStoredValue {
                    column: "caller_kind",
                    what: "a known Caller kind",
                    detail: format!("got '{kind_text}'"),
                }
            })?,
            caller_id: get(&row, "caller_id")?,
            caller_name: get(&row, "caller_name")?,
            client_name: get(&row, "client_name")?,
            secret_id: get(&row, "secret_id")?,
            repo: get(&row, "repo")?,
            action: get(&row, "action")?,
            count: get(&row, "count")?,
        });
    }
    Ok((items, total))
}

/// What one prune removed from the Audit tables.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrunedAudit {
    /// Audit events deleted.
    pub events: u64,
    /// Daily read-count rows deleted.
    pub read_counts: u64,
}

/// Deletes one batch of Audit entries and read counts older than `cutoff`.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a delete statement fails.
pub async fn prune(
    db: &impl ConnectionTrait,
    cutoff: DateTimeWithTimeZone,
    batch: u64,
) -> Result<PrunedAudit, DbError> {
    let mut ids: Vec<i64> = Vec::new();
    for row in rows(
        db,
        "SELECT id FROM audit_events WHERE at < $1 ORDER BY id ASC LIMIT $2",
        vec![Value::from(cutoff), Value::from(batch)],
    )
    .await?
    {
        ids.push(get(&row, "id")?);
    }
    let events = if ids.is_empty() {
        0
    } else {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM audit_events WHERE id = ANY($1::BIGINT[])",
            vec![bigint_array(&ids)],
        ))
        .await?
        .rows_affected()
    };
    let read_counts = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM audit_read_counts WHERE day < $1",
            vec![Value::from(cutoff.date_naive())],
        ))
        .await?
        .rows_affected();
    Ok(PrunedAudit {
        events,
        read_counts,
    })
}
