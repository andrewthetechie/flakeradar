//! Issue links: the issue a Test or Job points at, and its remembered close.
//!
//! One row of `issue_links` exists per Test or Job. A row in state `closed` is a
//! remembered completed close, not a live link: reads exclude it, filing may
//! replace it, and `reopenable` answers it while its Tracker and Destination still
//! match the Repo's current assignment. States `open`, `declined` and `moved` are
//! live links. Every check writes in one guarded statement keyed by the target,
//! Tracker and issue id, so a relink or unlink mid-check is never overwritten.
//!
//! The REST routes and MCP tools link and unlink, the GitHub filer stores the
//! issue it just filed, and the issue-state sync takes its rotation list from
//! [`linked_for_check`]. The rescore reset clears the fixed-note stamp through
//! [`clear_fixed_notes`] after its bulk update.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, Utc};
use flakeradar_core::{
    auth::{AuditOutcome, Caller, Scope as AccessScope},
    dto::JobOut,
    dto::MAX_ISSUE_NUMBER,
    dto::TestOut,
    helpers::issue_url,
    model::EntityKind,
    text::strip_wire_whitespace,
    tracker::{IssueOut, IssueState, TrackerKind},
};
use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, Statement, TransactionSession, TransactionTrait, Value,
};
use serde::Serialize;

use crate::attribution::int_array;
use crate::audit::{self, AuditRecord};
use crate::entity::{EntityOut, entity, entity_out, locked_entity_row};
use crate::error::DbError;
use crate::reads::ReadSettings;
use crate::sql::{get, one, rows};
use crate::trackers;

/// Whether only a GitHub Pipeline's Job can hold a link (ADR 0008); PR 1b removes
/// this per-target rule.
const fn github_provider_only(kind: EntityKind) -> bool {
    entity(kind).provider_only
}

/// What a link or unlink answered: the target's own response shape.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum LinkedOut {
    /// A Test, in the leaderboard shape.
    Test(TestOut),
    /// A Job, in the leaderboard shape.
    Job(JobOut),
}

/// A refused Issue-link operation; the text is the response `detail`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IssueLinkError {
    /// No such Test or Job.
    #[error("{0}")]
    NotFound(String),
    /// A different issue is already linked and the caller did not pass `replace`.
    #[error("{0}")]
    Conflict(String),
    /// The request breaks a link rule.
    #[error("{0}")]
    NotLinkable(String),
}

impl IssueLinkError {
    /// The response `detail` text.
    #[must_use]
    pub fn detail(&self) -> &str {
        match self {
            Self::NotFound(detail) | Self::Conflict(detail) | Self::NotLinkable(detail) => detail,
        }
    }
}

/// Everything a link engine can fail with.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// The link rules refused the request.
    #[error(transparent)]
    Refused(#[from] IssueLinkError),
    /// A statement failed.
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<DbErr> for LinkError {
    fn from(error: DbErr) -> Self {
        Self::Database(DbError::Database(error))
    }
}

/// One Test or Job an Issue link belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssueTarget {
    /// Whether the target is a Test or a Job.
    pub entity: EntityKind,
    /// The Test's or Job's id.
    pub entity_id: i32,
}

/// One live link, as the server reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLink {
    /// The Tracker's id.
    pub tracker_id: i32,
    /// The Tracker's name.
    pub tracker_name: String,
    /// The Tracker's kind.
    pub tracker_kind: TrackerKind,
    /// Where in the Tracker the issue lives.
    pub destination: String,
    /// The stable issue id.
    pub issue_id: String,
    /// The display key.
    pub key: String,
    /// The issue URL.
    pub url: String,
    /// The active state.
    pub state: IssueState,
    /// Whether FlakeRadar filed it.
    pub filed: bool,
    /// When the issue-state sync last checked it.
    pub checked_at: Option<DateTime<Utc>>,
    /// When a fixed-note comment was stamped.
    pub fixed_noted_at: Option<DateTime<Utc>>,
}

impl StoredLink {
    /// This link as the API's issue object.
    #[must_use]
    pub fn issue_out(&self) -> IssueOut {
        IssueOut {
            tracker: self.tracker_name.clone(),
            tracker_kind: self.tracker_kind,
            key: self.key.clone(),
            url: self.url.clone(),
            state: self.state,
        }
    }
}

/// One row of the sync's rotation list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedIssue {
    /// The Test's or Job's id.
    pub entity_id: i32,
    /// The Tracker holding the issue.
    pub tracker_id: i32,
    /// Where in the Tracker the issue lives.
    pub destination: String,
    /// The stable issue id.
    pub issue_id: String,
    /// The display key.
    pub key: String,
    /// The issue URL.
    pub url: String,
}

/// The completed close a reopen may revive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RememberedClose {
    /// The Tracker the issue lived on.
    pub tracker_id: i32,
    /// The Destination the issue lived in.
    pub destination: String,
    /// The stable issue id.
    pub issue_id: String,
    /// The display key.
    pub key: String,
    /// The issue URL.
    pub url: String,
    /// When the sync saw the completed close.
    pub closed_at: DateTime<Utc>,
}

/// The Repo's current assignment for one entity, as reopen matching reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReopenTarget {
    /// The Repo's current Tracker.
    pub tracker_id: i32,
    /// The Repo's current Destination.
    pub destination: String,
}

/// What filing a new issue asks the link store to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFiledLink {
    /// The Tracker, or `None` to use the Repo's assignment.
    pub tracker_id: Option<i32>,
    /// The Destination, or `None` to use the Repo's effective Destination.
    pub destination: Option<String>,
    /// The stable issue id.
    pub issue_id: String,
    /// The display key.
    pub key: String,
    /// The issue URL, when the kind does not build one from the number.
    pub url: String,
}

impl NewFiledLink {
    /// A GitHub issue number for the Repo's own Destination.
    #[must_use]
    pub fn from_number(number: i32) -> Self {
        Self {
            tracker_id: None,
            destination: None,
            issue_id: number.to_string(),
            key: number.to_string(),
            url: String::new(),
        }
    }
}

/// What storing a filed issue's link came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreFiled {
    /// The link is stored, replacing a closed row when one existed.
    Stored,
    /// A live link appeared between the candidate read and this store.
    AlreadyLinked,
    /// The Test or Job row was deleted.
    EntityGone,
    /// The Tracker row was deleted mid-filing.
    TrackerGone,
}

/// What one answered sync check decided about the row's link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// The answer changed no state; refresh key and URL and stamp the check.
    Kept {
        /// The refreshed display key.
        key: String,
        /// The refreshed URL.
        url: String,
    },
    /// The issue is open (including reopened after declined): live again.
    Open {
        /// The refreshed display key.
        key: String,
        /// The refreshed URL.
        url: String,
    },
    /// The issue was closed as declined: keep the link and state.
    Declined {
        /// The refreshed display key.
        key: String,
        /// The refreshed URL.
        url: String,
    },
    /// The issue closed as completed: remember the close and clear the link.
    Rearmed,
    /// The issue is gone: delete the row.
    Gone,
    /// The issue moved to another readable Destination with `state`.
    Moved {
        /// The new Destination.
        destination: String,
        /// The new stable issue id.
        issue_id: String,
        /// The new display key.
        key: String,
        /// The new URL.
        url: String,
        /// The state the moved issue reports.
        state: IssueState,
    },
}

/// The target column for `kind`.
fn target_column(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Test => "test_case_id",
        EntityKind::Job => "job_id",
    }
}

/// The value a target binds for its column.
fn target_value(target: IssueTarget) -> Value {
    match target.entity {
        EntityKind::Test => Value::from(target.entity_id),
        EntityKind::Job => Value::from(target.entity_id),
    }
}

/// Reads one live link in a transaction or connection.
async fn active_link(
    db: &impl ConnectionTrait,
    target: IssueTarget,
) -> Result<Option<StoredLink>, DbError> {
    let column = target_column(target.entity);
    let sql = format!(
        "SELECT il.tracker_id, tr.name AS tracker_name, tr.kind AS tracker_kind, \
         il.destination, il.issue_id, il.key, il.url, il.state, il.filed, \
         il.checked_at, il.fixed_noted_at \
         FROM issue_links il JOIN trackers tr ON tr.id = il.tracker_id \
         WHERE il.{column} = $1 AND il.state <> 'closed'"
    );
    let row = one(db, sql, vec![target_value(target)]).await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let state_text: String = get(&row, "state")?;
    let state = IssueState::from_wire(&state_text).ok_or_else(|| DbError::UnusableStoredValue {
        column: "issue_links.state",
        what: "an Issue link state",
        detail: state_text.clone(),
    })?;
    let kind_text: String = get(&row, "tracker_kind")?;
    let tracker_kind =
        TrackerKind::from_wire(&kind_text).ok_or_else(|| DbError::UnusableStoredValue {
            column: "trackers.kind",
            what: "a Tracker kind",
            detail: kind_text.clone(),
        })?;
    Ok(Some(StoredLink {
        tracker_id: get(&row, "tracker_id")?,
        tracker_name: get(&row, "tracker_name")?,
        tracker_kind,
        destination: get(&row, "destination")?,
        issue_id: get(&row, "issue_id")?,
        key: get(&row, "key")?,
        url: get(&row, "url")?,
        state,
        filed: get(&row, "filed")?,
        checked_at: crate::sql::optional_timestamp(&row, "checked_at")?,
        fixed_noted_at: crate::sql::optional_timestamp(&row, "fixed_noted_at")?,
    }))
}

/// One Test's or Job's live Issue link, or `None` when it is unlinked or its last
/// close is only remembered.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn link_of(
    db: &impl ConnectionTrait,
    target: IssueTarget,
) -> Result<Option<StoredLink>, DbError> {
    active_link(db, target).await
}

/// Reads the link columns of an already-selected row: kept for compatibility with
/// the old callers until they query [`link_of`] directly.
pub(crate) fn check_link(
    target: EntityKind,
    current: Option<&StoredLink>,
    number: i64,
    destination: &str,
    url: Option<&str>,
    replace: bool,
) -> Result<(), IssueLinkError> {
    if !(1..=MAX_ISSUE_NUMBER).contains(&number) {
        return Err(IssueLinkError::NotLinkable(format!(
            "number must be between 1 and {MAX_ISSUE_NUMBER}"
        )));
    }
    let expected = issue_url(destination, Some(number)).unwrap_or_default();
    if let Some(url) = url {
        let normalized = strip_wire_whitespace(url)
            .trim_end_matches('/')
            .to_lowercase();
        if normalized != expected {
            return Err(IssueLinkError::NotLinkable(format!(
                "url must be {expected}: the issue must be in the {}'s Destination",
                target.name()
            )));
        }
    }
    if let Some(current) = current
        && current.issue_id != number.to_string()
        && !replace
    {
        return Err(IssueLinkError::Conflict(format!(
            "{} already links issue #{}; pass replace=true to replace it",
            target.name(),
            current.key
        )));
    }
    Ok(())
}

/// The response shape of one locked row.
fn out_for(
    target: EntityKind,
    row: &sea_orm::QueryResult,
    settings: &ReadSettings,
) -> Result<LinkedOut, DbError> {
    match entity_out(row, target, settings)? {
        EntityOut::Test(test) => Ok(LinkedOut::Test(test)),
        EntityOut::Job(job) => Ok(LinkedOut::Job(job)),
    }
}

/// Opens a transaction and locks one Test's or Job's row.
async fn lock_or_not_found<Db: ConnectionTrait + TransactionTrait>(
    db: &Db,
    target: EntityKind,
    target_id: i64,
    settings: &ReadSettings,
) -> Result<(Db::Transaction, sea_orm::QueryResult), LinkError> {
    let transaction = db.begin().await?;
    let Some(row) = locked_entity_row(&transaction, target, target_id, settings).await? else {
        transaction.rollback().await?;
        return Err(IssueLinkError::NotFound(format!("{} not found", target.name())).into());
    };
    Ok((transaction, row))
}

/// Re-reads the locked row as its response shape and commits.
async fn finish_locked<Txn: ConnectionTrait + TransactionSession>(
    tx: Txn,
    target: EntityKind,
    target_id: i64,
    settings: &ReadSettings,
) -> Result<LinkedOut, LinkError> {
    let Some(fresh) = locked_entity_row(&tx, target, target_id, settings).await? else {
        tx.rollback().await?;
        return Err(IssueLinkError::NotFound(format!("{} not found", target.name())).into());
    };
    let out = out_for(target, &fresh, settings)?;
    tx.commit().await?;
    Ok(out)
}

/// Resolves the Repo's effective Tracker and Destination for a link write,
/// creating the default GitHub Tracker when the install has none.
async fn resolved_assignment(
    db: &impl ConnectionTrait,
    repo: &str,
    now: DateTime<Utc>,
) -> Result<(i32, String), LinkError> {
    let mut assignments = trackers::assignments_for_repos(db, &[repo.to_owned()]).await?;
    let Some(assignment) = assignments.remove(repo) else {
        return Err(IssueLinkError::NotFound(format!("Repo {repo} not found")).into());
    };
    let (tracker, destination) = match (assignment.tracker, assignment.destination) {
        (Some(tracker), Some(destination)) => (tracker, destination),
        _ => {
            let id = trackers::ensure_default_github_tracker(db, now).await?;
            let tracker = trackers::tracker_row(db, id).await?.ok_or_else(|| {
                IssueLinkError::NotFound("the default Tracker is missing".to_owned())
            })?;
            let destination = tracker
                .default_destination
                .clone()
                .unwrap_or_else(|| repo.to_owned());
            (tracker, destination)
        }
    };
    if !tracker.kind.is_forge() && destination.is_empty() {
        return Err(IssueLinkError::NotLinkable(
            "the Repo's Destination is required for a plugin Tracker".to_owned(),
        )
        .into());
    }
    Ok((tracker.id, destination))
}

/// Links `number` to one Test or Job: the one link engine.
///
/// # Errors
///
/// Returns [`LinkError::Refused`] for a 404, 409 or 422 the rules produce, and
/// [`LinkError::Database`] when a statement fails.
#[expect(
    clippy::too_many_arguments,
    reason = "the write names the Access Scope, Caller, IP, target, issue and read settings"
)]
pub async fn link_issue(
    db: &(impl ConnectionTrait + TransactionTrait),
    access: &AccessScope,
    caller: &Caller,
    ip: Option<&str>,
    target: EntityKind,
    target_id: i64,
    number: i64,
    url: Option<&str>,
    replace: bool,
    settings: &ReadSettings,
) -> Result<LinkedOut, LinkError> {
    let (transaction, row) = lock_or_not_found(db, target, target_id, settings).await?;
    let repo: String = get(&row, "repo_name")?;
    if !access.contains(&repo) {
        transaction.rollback().await?;
        return Err(IssueLinkError::NotFound(format!("{} not found", target.name())).into());
    }
    if github_provider_only(target) {
        let provider: String = get(&row, "provider")?;
        if provider != "github" {
            transaction.rollback().await?;
            return Err(IssueLinkError::NotLinkable(
                "Only Jobs of GitHub Pipelines can link a GitHub issue".to_owned(),
            )
            .into());
        }
    }
    let issue_target = IssueTarget {
        entity: target,
        entity_id: i32::try_from(target_id).unwrap_or(i32::MAX),
    };
    let current = active_link(&transaction, issue_target).await?;
    let (tracker_id, destination) = resolved_assignment(
        &transaction,
        &repo,
        settings.clock.now().with_timezone(&Utc),
    )
    .await?;
    if let Err(error) = check_link(target, current.as_ref(), number, &destination, url, replace) {
        transaction.rollback().await?;
        return Err(error.into());
    }
    let issue_id = number.to_string();
    let key = issue_id.clone();
    let link_url = issue_url(&destination, Some(number)).unwrap_or_default();
    let same = current
        .as_ref()
        .is_some_and(|link| link.issue_id == issue_id);
    if same {
        let column = target_column(target);
        let sql = format!(
            "UPDATE issue_links SET tracker_id = $2, destination = $3, key = $4, url = $5, \
             filed = false WHERE {column} = $1 AND issue_id = $6 AND state <> 'closed'"
        );
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    target_value(issue_target),
                    Value::from(tracker_id),
                    Value::from(destination.clone()),
                    Value::from(key),
                    Value::from(link_url),
                    Value::from(issue_id.clone()),
                ],
            ))
            .await?;
    } else {
        let (column, other_column, other_value) = match target {
            EntityKind::Test => ("test_case_id", "job_id", Value::from(None::<i32>)),
            EntityKind::Job => ("job_id", "test_case_id", Value::from(None::<i32>)),
        };
        let sql = format!(
            "INSERT INTO issue_links ({column}, {other_column}, tracker_id, destination, issue_id, key, url, state, filed, checked_at, fixed_noted_at, closed_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'open', false, NULL, NULL, NULL) \
             ON CONFLICT ({column}) WHERE {column} IS NOT NULL DO UPDATE SET \
             tracker_id = EXCLUDED.tracker_id, destination = EXCLUDED.destination, \
             issue_id = EXCLUDED.issue_id, key = EXCLUDED.key, url = EXCLUDED.url, \
             state = 'open', filed = false, checked_at = NULL, fixed_noted_at = NULL, \
             closed_at = NULL"
        );
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    target_value(issue_target),
                    other_value,
                    Value::from(tracker_id),
                    Value::from(destination),
                    Value::from(issue_id.clone()),
                    Value::from(key),
                    Value::from(link_url),
                ],
            ))
            .await?;
    }
    let audit_target = format!("{}:{target_id}", target.as_str());
    audit::record(
        &transaction,
        AuditRecord {
            caller,
            ip,
            action: "issue.link",
            repo: Some(&repo),
            target: Some(&audit_target),
            outcome: AuditOutcome::Ok,
            detail: None,
            at: settings.clock.now(),
        },
    )
    .await?;
    let out = finish_locked(transaction, target, target_id, settings).await?;
    tracing::info!(
        name: "db.issue_link.linked",
        repo = %repo,
        number,
        target = target.as_str(),
        entity_id = target_id,
        previous = ?current.as_ref().map(|link| link.key.as_str()),
        "linked an issue"
    );
    Ok(out)
}

/// Removes one Test's or Job's link and remembered close: the one unlink engine.
///
/// # Errors
///
/// Returns [`LinkError::Refused`] for an unknown Test or Job and
/// [`LinkError::Database`] when a statement fails.
pub async fn unlink_issue(
    db: &(impl ConnectionTrait + TransactionTrait),
    access: &AccessScope,
    caller: &Caller,
    ip: Option<&str>,
    target: EntityKind,
    target_id: i64,
    settings: &ReadSettings,
) -> Result<LinkedOut, LinkError> {
    let (transaction, row) = lock_or_not_found(db, target, target_id, settings).await?;
    let repo: String = get(&row, "repo_name")?;
    if !access.contains(&repo) {
        transaction.rollback().await?;
        return Err(IssueLinkError::NotFound(format!("{} not found", target.name())).into());
    }
    let issue_target = IssueTarget {
        entity: target,
        entity_id: i32::try_from(target_id).unwrap_or(i32::MAX),
    };
    let previous = active_link(&transaction, issue_target).await?;
    let column = target_column(target);
    let sql = format!("DELETE FROM issue_links WHERE {column} = $1");
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [target_value(issue_target)],
        ))
        .await?;
    let audit_target = format!("{}:{target_id}", target.as_str());
    audit::record(
        &transaction,
        AuditRecord {
            caller,
            ip,
            action: "issue.unlink",
            repo: Some(&repo),
            target: Some(&audit_target),
            outcome: AuditOutcome::Ok,
            detail: None,
            at: settings.clock.now(),
        },
    )
    .await?;
    let out = finish_locked(transaction, target, target_id, settings).await?;
    if let Some(previous) = previous {
        tracing::info!(
            name: "db.issue_link.unlinked",
            repo = %repo,
            number = %previous.key,
            target = target.as_str(),
            entity_id = target_id,
            "unlinked an issue"
        );
    }
    Ok(out)
}

/// This target's live linked rows in check order, open and declined only.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn linked_for_check(
    db: &impl ConnectionTrait,
    target: EntityKind,
    batch: i64,
) -> Result<Vec<LinkedIssue>, DbError> {
    let column = target_column(target);
    let sql = format!(
        "SELECT il.{column} AS entity_id, il.tracker_id, il.destination, il.issue_id, \
         il.key, il.url FROM issue_links il \
         WHERE il.{column} IS NOT NULL AND il.state IN ('open', 'declined') \
         ORDER BY il.checked_at ASC NULLS FIRST, il.id LIMIT $1"
    );
    let mut linked = Vec::new();
    for row in rows(db, &sql, vec![Value::from(batch)]).await? {
        linked.push(LinkedIssue {
            entity_id: get(&row, "entity_id")?,
            tracker_id: get(&row, "tracker_id")?,
            destination: get(&row, "destination")?,
            issue_id: get(&row, "issue_id")?,
            key: get(&row, "key")?,
            url: get(&row, "url")?,
        });
    }
    Ok(linked)
}

/// The Repo name one entity belongs to, or `None` when the row is gone.
async fn entity_repo(
    db: &impl ConnectionTrait,
    target: IssueTarget,
) -> Result<Option<String>, DbError> {
    let sql = match target.entity {
        EntityKind::Test => {
            "SELECT r.name AS repo_name FROM test_cases t \
             JOIN projects p ON p.id = t.project_id JOIN repos r ON r.id = p.repo_id \
             WHERE t.id = $1"
        }
        EntityKind::Job => {
            "SELECT r.name AS repo_name FROM jobs j \
             JOIN pipelines p ON p.id = j.pipeline_id JOIN repos r ON r.id = p.repo_id \
             WHERE j.id = $1"
        }
    };
    let row = one(db, sql, vec![target_value(target)]).await?;
    row.map(|row| get(&row, "repo_name")).transpose()
}

/// The SQLSTATE and constraint of a foreign-key failure, when it is one.
fn fk_violation(error: &DbErr) -> Option<String> {
    let text = error.to_string();
    if !text.contains("23503") && !text.contains("foreign key constraint") {
        return None;
    }
    for name in [
        "issue_links_test_case_id_fkey",
        "issue_links_job_id_fkey",
        "issue_links_tracker_id_fkey",
    ] {
        if text.contains(name) {
            return Some(name.to_owned());
        }
    }
    None
}

/// Stores the issue FlakeRadar just filed: one upsert that replaces a closed row
/// and leaves a live link alone.
///
/// Answers [`StoreFiled::AlreadyLinked`] when a live link appeared between the
/// candidate read and this store, [`StoreFiled::EntityGone`] when the Test or Job
/// row was deleted, and [`StoreFiled::TrackerGone`] when the Tracker row was
/// deleted mid-filing.
///
/// # Errors
///
/// Returns [`DbError::Database`] for a failure other than those three outcomes.
pub async fn store_filed_link(
    db: &impl ConnectionTrait,
    target: IssueTarget,
    link: NewFiledLink,
    now: DateTime<Utc>,
) -> Result<StoreFiled, DbError> {
    let Some(repo) = entity_repo(db, target).await? else {
        return Ok(StoreFiled::EntityGone);
    };
    let (tracker_id, destination) = match (link.tracker_id, link.destination.clone()) {
        (Some(tracker_id), Some(destination)) => (tracker_id, destination),
        (provided_tracker, provided_destination) => {
            let assignment = trackers::assignments_for_repos(db, &[repo.clone()])
                .await?
                .remove(&repo);
            let assignment_tracker = assignment.as_ref().and_then(|item| item.tracker.as_ref());
            match (provided_tracker, assignment_tracker, provided_destination) {
                (Some(id), _, Some(destination)) => (id, destination),
                (Some(id), _, None) => {
                    let tracker = trackers::tracker_row(db, id).await?.ok_or_else(|| {
                        DbError::Database(DbErr::RecordNotFound("Tracker not found".to_owned()))
                    })?;
                    let destination = tracker
                        .default_destination
                        .clone()
                        .or_else(|| tracker.kind.is_forge().then(|| repo.clone()))
                        .unwrap_or_default();
                    (id, destination)
                }
                (None, Some(tracker), Some(destination)) => (tracker.id, destination),
                (None, Some(tracker), None) => {
                    let destination = assignment
                        .as_ref()
                        .and_then(|item| item.destination.clone())
                        .or_else(|| tracker.default_destination.clone())
                        .or_else(|| tracker.kind.is_forge().then(|| repo.clone()))
                        .unwrap_or_default();
                    (tracker.id, destination)
                }
                (None, None, destination) => {
                    let id = trackers::ensure_default_github_tracker(db, now).await?;
                    let tracker = trackers::tracker_row(db, id).await?.ok_or_else(|| {
                        DbError::Database(DbErr::RecordNotFound(
                            "default Tracker missing".to_owned(),
                        ))
                    })?;
                    let destination = destination
                        .or_else(|| tracker.default_destination.clone())
                        .unwrap_or_else(|| repo.clone());
                    (tracker.id, destination)
                }
            }
        }
    };
    let issue_url_value = if link.url.is_empty() {
        let number = link.issue_id.parse::<i64>().ok();
        issue_url(&destination, number).unwrap_or_default()
    } else {
        link.url.clone()
    };
    let column = match target.entity {
        EntityKind::Test => "test_case_id",
        EntityKind::Job => "job_id",
    };
    let sql = format!(
        "INSERT INTO issue_links ({column}, tracker_id, destination, issue_id, key, url, state, \
         filed, checked_at, fixed_noted_at, closed_at) \
         VALUES ($1, $2, $3, $4, $5, $6, 'open', true, NULL, NULL, NULL) \
         ON CONFLICT ({column}) WHERE {column} IS NOT NULL DO UPDATE SET \
         tracker_id = EXCLUDED.tracker_id, destination = EXCLUDED.destination, \
         issue_id = EXCLUDED.issue_id, key = EXCLUDED.key, url = EXCLUDED.url, \
         state = 'open', filed = true, checked_at = NULL, fixed_noted_at = NULL, \
         closed_at = NULL \
         WHERE issue_links.state = 'closed'"
    );
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [
                target_value(target),
                Value::from(tracker_id),
                Value::from(destination),
                Value::from(link.issue_id),
                Value::from(link.key),
                Value::from(issue_url_value),
            ],
        ))
        .await;
    match result {
        Ok(done) if done.rows_affected() == 0 => Ok(StoreFiled::AlreadyLinked),
        Ok(_) => Ok(StoreFiled::Stored),
        Err(error) => match fk_violation(&error).as_deref() {
            Some("issue_links_test_case_id_fkey" | "issue_links_job_id_fkey") => {
                Ok(StoreFiled::EntityGone)
            }
            Some("issue_links_tracker_id_fkey") => Ok(StoreFiled::TrackerGone),
            _ => Err(DbError::Database(error)),
        },
    }
}

/// Records one sync check in one statement guarded on the Tracker and issue id.
///
/// The guard means a relink, unlink or replacement mid-check survives. `Rearmed`
/// writes state `closed` with `closed_at = at`; `Gone` deletes the row; `Open`,
/// `Declined`, `Kept` and `Moved` update key/URL and stamp the check. Answers
/// whether a row changed.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn record_check(
    db: &impl ConnectionTrait,
    target: IssueTarget,
    tracker_id: i32,
    issue_id: &str,
    check: Check,
    at: DateTime<Utc>,
) -> Result<bool, DbError> {
    let column = target_column(target.entity);
    let rows_affected = match &check {
        Check::Gone => {
            let sql = format!(
                "DELETE FROM issue_links WHERE {column} = $1 AND tracker_id = $2 \
                 AND issue_id = $3 AND state <> 'closed'"
            );
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    target_value(target),
                    Value::from(tracker_id),
                    Value::from(issue_id.to_owned()),
                ],
            ))
            .await?
            .rows_affected()
        }
        Check::Kept { key, url } => {
            let sql = format!(
                "UPDATE issue_links SET key = $4, url = $5, checked_at = $6 \
                 WHERE {column} = $1 AND tracker_id = $2 AND issue_id = $3 AND state <> 'closed'"
            );
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    target_value(target),
                    Value::from(tracker_id),
                    Value::from(issue_id.to_owned()),
                    Value::from(key.clone()),
                    Value::from(url.clone()),
                    Value::from(at),
                ],
            ))
            .await?
            .rows_affected()
        }
        Check::Open { key, url } | Check::Declined { key, url } => {
            let state = match check {
                Check::Open { .. } => "open",
                _ => "declined",
            };
            let sql = format!(
                "UPDATE issue_links SET state = $7, closed_at = NULL, key = $4, url = $5, \
                 checked_at = $6 \
                 WHERE {column} = $1 AND tracker_id = $2 AND issue_id = $3 AND state <> 'closed'"
            );
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    target_value(target),
                    Value::from(tracker_id),
                    Value::from(issue_id.to_owned()),
                    Value::from(key.clone()),
                    Value::from(url.clone()),
                    Value::from(at),
                    Value::from(state),
                ],
            ))
            .await?
            .rows_affected()
        }
        Check::Rearmed => {
            let sql = format!(
                "UPDATE issue_links SET state = 'closed', closed_at = $4, checked_at = $4, \
                 fixed_noted_at = NULL \
                 WHERE {column} = $1 AND tracker_id = $2 AND issue_id = $3 AND state <> 'closed'"
            );
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    target_value(target),
                    Value::from(tracker_id),
                    Value::from(issue_id.to_owned()),
                    Value::from(at),
                ],
            ))
            .await?
            .rows_affected()
        }
        Check::Moved {
            destination,
            issue_id: new_id,
            key,
            url,
            state,
        } => {
            let sql = format!(
                "UPDATE issue_links SET destination = $4, issue_id = $5, key = $6, url = $7, \
                 state = $8, closed_at = NULL, checked_at = $9 \
                 WHERE {column} = $1 AND tracker_id = $2 AND issue_id = $3 AND state <> 'closed'"
            );
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    target_value(target),
                    Value::from(tracker_id),
                    Value::from(issue_id.to_owned()),
                    Value::from(destination.clone()),
                    Value::from(new_id.clone()),
                    Value::from(key.clone()),
                    Value::from(url.clone()),
                    Value::from(state.as_str()),
                    Value::from(at),
                ],
            ))
            .await?
            .rows_affected()
        }
    };
    Ok(rows_affected > 0)
}

/// The largest reopen window `TimeDelta` can represent, in days.
const MAX_REOPEN_DAYS: i64 = 100_000;

/// The completed closes still inside the window whose Tracker and Destination
/// match the Repo's current assignment, keyed by entity id.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the read fails.
pub async fn reopenable(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    current: &BTreeMap<i32, ReopenTarget>,
    reopen_days: i64,
    now: DateTime<Utc>,
) -> Result<BTreeMap<i32, RememberedClose>, DbError> {
    let mut closes = BTreeMap::new();
    if reopen_days <= 0 || current.is_empty() {
        return Ok(closes);
    }
    let window = TimeDelta::days(reopen_days.clamp(0, MAX_REOPEN_DAYS));
    let column = target_column(kind);
    let ids: Vec<i32> = current.keys().copied().collect();
    let sql = format!(
        "SELECT il.{column} AS entity_id, il.tracker_id, il.destination, il.issue_id, \
         il.key, il.url, il.closed_at \
         FROM issue_links il WHERE il.{column} = ANY($1::INTEGER[]) AND il.state = 'closed'"
    );
    for row in rows(db, &sql, vec![int_array(&ids)]).await? {
        let entity_id: i32 = get(&row, "entity_id")?;
        let tracker_id: i32 = get(&row, "tracker_id")?;
        let destination: String = get(&row, "destination")?;
        let Some(target) = current.get(&entity_id) else {
            continue;
        };
        if target.tracker_id != tracker_id || target.destination != destination {
            continue;
        }
        let closed_at: DateTime<Utc> = crate::sql::timestamp(&row, "closed_at")?;
        if now.signed_duration_since(closed_at) > window {
            continue;
        }
        let _ = closes.insert(
            entity_id,
            RememberedClose {
                tracker_id,
                destination,
                issue_id: get(&row, "issue_id")?,
                key: get(&row, "key")?,
                url: get(&row, "url")?,
                closed_at,
            },
        );
    }
    Ok(closes)
}

/// Clears the fixed-note stamp on the live links of `ids`, as a failing Run does.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn clear_fixed_notes(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    ids: &[i32],
) -> Result<(), DbError> {
    if ids.is_empty() {
        return Ok(());
    }
    let column = target_column(kind);
    let sql = format!(
        "UPDATE issue_links SET fixed_noted_at = NULL \
         WHERE {column} = ANY($1::INTEGER[]) AND fixed_noted_at IS NOT NULL"
    );
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [int_array(ids)],
    ))
    .await?;
    Ok(())
}

/// The filing gate's link condition, as one `WHERE` clause for `alias`'s table.
#[must_use]
pub(crate) fn unlinked(alias: &str, kind: EntityKind) -> String {
    let column = target_column(kind);
    format!(
        "NOT EXISTS (SELECT 1 FROM issue_links il WHERE il.{column} = {alias}.id \
         AND il.state <> 'closed')"
    )
}

/// The fixed-note gate's link condition, as one `WHERE` clause for `alias`'s table.
#[must_use]
pub(crate) fn fix_unnoted(alias: &str, kind: EntityKind) -> String {
    let column = target_column(kind);
    format!(
        "EXISTS (SELECT 1 FROM issue_links il WHERE il.{column} = {alias}.id \
         AND il.state = 'open' AND il.fixed_noted_at IS NULL)"
    )
}

/// What a conditional fixed-note stamp found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteStamp {
    /// Whether the stamp landed.
    pub stamped: bool,
    /// The row's state when the stamp did not land, or `None` when the row is gone.
    pub state: Option<NoteRowState>,
}

/// The two row values a refused fixed-note stamp reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteRowState {
    /// The Clean streak the row held when the stamp was refused.
    pub clean_streak: i32,
    /// The live issue id the row still holds, when it has one.
    pub issue_id: Option<String>,
}

/// Lands the fixed-note stamp only while the live link is still noteable.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn stamp_fixed_note(
    db: &impl ConnectionTrait,
    target: EntityKind,
    target_id: i64,
    issue_id: &str,
    threshold: i32,
    at: DateTime<Utc>,
) -> Result<NoteStamp, DbError> {
    let (table, column, owner) = match target {
        EntityKind::Test => ("test_cases", "test_case_id", "t"),
        EntityKind::Job => ("jobs", "job_id", "j"),
    };
    let sql = format!(
        "UPDATE issue_links il SET fixed_noted_at = $4 FROM {table} {owner} \
         WHERE il.{column} = {owner}.id AND {owner}.id = $1 AND il.issue_id = $2 \
         AND il.state = 'open' AND il.fixed_noted_at IS NULL AND {owner}.clean_streak >= $3"
    );
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [
                Value::from(target_id),
                Value::from(issue_id.to_owned()),
                Value::from(threshold),
                Value::from(at),
            ],
        ))
        .await?;
    if result.rows_affected() > 0 {
        return Ok(NoteStamp {
            stamped: true,
            state: None,
        });
    }
    let sql = format!(
        "SELECT {owner}.clean_streak, il.issue_id FROM {table} {owner} \
         LEFT JOIN issue_links il ON il.{column} = {owner}.id AND il.state = 'open' \
         WHERE {owner}.id = $1"
    );
    let state = one(db, &sql, vec![Value::from(target_id)]).await?;
    let state = match state {
        Some(row) => Some(NoteRowState {
            clean_streak: get(&row, "clean_streak")?,
            issue_id: get(&row, "issue_id")?,
        }),
        None => None,
    };
    Ok(NoteStamp {
        stamped: false,
        state,
    })
}
