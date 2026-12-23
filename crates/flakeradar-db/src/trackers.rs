//! Tracker rows and Repo assignment: who files a Repo's issues and where.
//!
//! A Repo uses the default Tracker, a named Tracker or none, and its effective
//! Destination is the Repo's own, else the Tracker's default, else its own name
//! on a Forge. `TrackerRow` carries no credential: the sealed columns are read
//! only by the server's registry, so a DTO or log line can never print them.
//!
//! The migration creates a default GitHub Tracker only when legacy issues exist.
//! A first stored Issue link on an install without one calls
//! [`ensure_default_github_tracker`], whose insert is safe under two writers.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use flakeradar_core::tracker::{ForgeKind, TrackerKind};
use sea_orm::{ConnectionTrait, DbErr, Value};

use crate::error::DbError;
use crate::sql::{get, one, optional_timestamp, rows, text_array};

/// One Tracker without its credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerRow {
    /// The Tracker's id.
    pub id: i32,
    /// The Tracker's display and audit name.
    pub name: String,
    /// The Tracker's kind.
    pub kind: TrackerKind,
    /// The configured server address.
    pub address: String,
    /// The label FlakeRadar applies to filed issues.
    pub issue_label: String,
    /// The label that means a declined issue on kinds without a close reason.
    pub declined_label: String,
    /// The Destination used when a Repo names none.
    pub default_destination: Option<String>,
    /// Whether the Tracker files and checks.
    pub enabled: bool,
    /// Whether this is the default Tracker.
    pub is_default: bool,
    /// When the Tracker last had an accepted call.
    pub last_success_at: Option<DateTime<Utc>>,
    /// When the Tracker last failed.
    pub last_error_at: Option<DateTime<Utc>>,
    /// The last failure text, never a credential.
    pub last_error: Option<String>,
}

/// A Repo's Forge, when one is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoForge {
    /// The Forge kind.
    pub kind: ForgeKind,
    /// The Forge address, such as `github.com`.
    pub address: String,
}

/// A Repo's Tracker, Destination override, default choice and Forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoAssignment {
    /// The Repo's name.
    pub repo: String,
    /// The Tracker the Repo uses, or `None` when it uses none or no default exists.
    pub tracker: Option<TrackerRow>,
    /// The Repo's own Destination override, when one is set.
    pub destination: Option<String>,
    /// Whether the Repo uses the default Tracker.
    pub uses_default: bool,
    /// The Repo's known Forge, when one is set.
    pub forge: Option<RepoForge>,
}

/// Why a Repo has no usable Tracker and Destination.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AssignmentError {
    /// The Repo does not exist.
    #[error("Repo {0} not found")]
    RepoNotFound(String),
    /// The Repo is set to use no Tracker.
    #[error("the Repo uses no Tracker")]
    NoTracker,
    /// The Repo needs a Destination for its plugin Tracker.
    #[error("the Repo's Destination is required")]
    MissingDestination,
}

/// Everything resolving a Repo's assignment can fail with.
#[derive(Debug, thiserror::Error)]
pub enum ResolveAssignmentError {
    /// The Repo has no Tracker or Destination for a link.
    #[error(transparent)]
    Refused(#[from] AssignmentError),
    /// A statement failed.
    #[error(transparent)]
    Database(#[from] DbError),
}

/// One Tracker row from columns using the `tracker_` prefix and a known id.
fn tracker_row_fields(
    row: &sea_orm::QueryResult,
    prefix: &str,
    id: i32,
) -> Result<TrackerRow, DbError> {
    let kind_text: String = get(row, &format!("{prefix}kind"))?;
    let kind = TrackerKind::from_wire(&kind_text).ok_or_else(|| DbError::UnusableStoredValue {
        column: "trackers.kind",
        what: "a Tracker kind",
        detail: kind_text.clone(),
    })?;
    Ok(TrackerRow {
        id,
        name: get(row, &format!("{prefix}name"))?,
        kind,
        address: get(row, &format!("{prefix}address"))?,
        issue_label: get(row, &format!("{prefix}issue_label"))?,
        declined_label: get(row, &format!("{prefix}declined_label"))?,
        default_destination: get(row, &format!("{prefix}default_destination"))?,
        enabled: get(row, &format!("{prefix}enabled"))?,
        is_default: get(row, &format!("{prefix}is_default"))?,
        last_success_at: optional_timestamp(row, &format!("{prefix}last_success_at"))?,
        last_error_at: optional_timestamp(row, &format!("{prefix}last_error_at"))?,
        last_error: get(row, &format!("{prefix}last_error"))?,
    })
}

/// One Tracker read from a row whose columns use the `tracker_` prefix.
fn tracker_row_from(
    row: &sea_orm::QueryResult,
    prefix: &str,
) -> Result<Option<TrackerRow>, DbError> {
    let id: Option<i32> = get(row, &format!("{prefix}id"))?;
    let Some(id) = id else {
        return Ok(None);
    };
    tracker_row_fields(row, prefix, id).map(Some)
}

/// Every Tracker, ordered by id.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails, or
/// [`DbError::UnusableStoredValue`] for a kind the four variants do not cover.
pub async fn list_trackers(db: &impl ConnectionTrait) -> Result<Vec<TrackerRow>, DbError> {
    let sql = "SELECT id AS tracker_id, name AS tracker_name, kind AS tracker_kind, \
        address AS tracker_address, issue_label AS tracker_issue_label, \
        declined_label AS tracker_declined_label, \
        default_destination AS tracker_default_destination, enabled AS tracker_enabled, \
        is_default AS tracker_is_default, last_success_at AS tracker_last_success_at, \
        last_error_at AS tracker_last_error_at, last_error AS tracker_last_error \
        FROM trackers ORDER BY id";
    let mut trackers = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        let id: i32 = get(&row, "tracker_id")?;
        trackers.push(tracker_row_fields(&row, "tracker_", id)?);
    }
    Ok(trackers)
}

/// One Tracker by id, without its credential.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn tracker_row(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<TrackerRow>, DbError> {
    let sql = "SELECT id AS tracker_id, name AS tracker_name, kind AS tracker_kind, \
        address AS tracker_address, issue_label AS tracker_issue_label, \
        declined_label AS tracker_declined_label, \
        default_destination AS tracker_default_destination, enabled AS tracker_enabled, \
        is_default AS tracker_is_default, last_success_at AS tracker_last_success_at, \
        last_error_at AS tracker_last_error_at, last_error AS tracker_last_error \
        FROM trackers WHERE id = $1";
    let row = one(db, sql, vec![Value::from(id)]).await?;
    match row {
        Some(row) => {
            let id: i32 = get(&row, "tracker_id")?;
            tracker_row_fields(&row, "tracker_", id).map(Some)
        }
        None => Ok(None),
    }
}

/// The default GitHub Tracker's id, creating it when none exists.
///
/// The insert runs in the caller's transaction and is a no-op when another writer
/// already made a default or the name `GitHub`, so two first links cannot make
/// two rows. The `GitHub` row is a Forge Tracker without a credential, which
/// accepts links and builds URLs; a token still comes from the server's setting
/// until PR 1b moves credentials onto Tracker rows.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails or no default exists
/// because another row already owns the name `GitHub`.
pub async fn ensure_default_github_tracker(
    db: &impl ConnectionTrait,
    now: DateTime<Utc>,
) -> Result<i32, DbError> {
    Ok(ensure_default_row(db, now).await?.id)
}

/// The default GitHub Tracker row, creating it when none exists.
async fn ensure_default_row(
    db: &impl ConnectionTrait,
    now: DateTime<Utc>,
) -> Result<TrackerRow, DbError> {
    let sql = "INSERT INTO trackers (name, kind, address, issue_label, declined_label, \
        enabled, is_default, created_at, updated_at) \
        SELECT 'GitHub', 'github', 'https://github.com', 'flakeradar', 'wontfix', \
        true, true, $1, $1 \
        WHERE NOT EXISTS (SELECT 1 FROM trackers WHERE is_default) \
        ON CONFLICT DO NOTHING";
    db.execute_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        sql,
        [Value::from(now)],
    ))
    .await?;
    let sql = "SELECT id AS tracker_id, name AS tracker_name, kind AS tracker_kind, \
        address AS tracker_address, issue_label AS tracker_issue_label, \
        declined_label AS tracker_declined_label, \
        default_destination AS tracker_default_destination, enabled AS tracker_enabled, \
        is_default AS tracker_is_default, last_success_at AS tracker_last_success_at, \
        last_error_at AS tracker_last_error_at, last_error AS tracker_last_error \
        FROM trackers WHERE is_default";
    let row = one(db, sql.to_owned(), Vec::new()).await?;
    match row {
        Some(row) => {
            let id: i32 = get(&row, "tracker_id")?;
            tracker_row_fields(&row, "tracker_", id)
        }
        None => Err(DbError::Database(DbErr::RecordNotFound(
            "the default Tracker was not created".to_owned(),
        ))),
    }
}

/// The Repo assignments for `repos`, keyed by Repo name.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn assignments_for_repos(
    db: &impl ConnectionTrait,
    repos: &[String],
) -> Result<BTreeMap<String, RepoAssignment>, DbError> {
    let mut assignments = BTreeMap::new();
    if repos.is_empty() {
        return Ok(assignments);
    }
    let sql = "SELECT r.name AS repo_name, r.destination AS repo_destination, \
        r.use_default_tracker AS repo_uses_default, r.forge_kind, r.forge_address, \
        tr.id AS tracker_id, tr.name AS tracker_name, tr.kind AS tracker_kind, \
        tr.address AS tracker_address, tr.issue_label AS tracker_issue_label, \
        tr.declined_label AS tracker_declined_label, \
        tr.default_destination AS tracker_default_destination, \
        tr.enabled AS tracker_enabled, tr.is_default AS tracker_is_default, \
        tr.last_success_at AS tracker_last_success_at, \
        tr.last_error_at AS tracker_last_error_at, tr.last_error AS tracker_last_error \
        FROM repos r \
        LEFT JOIN trackers manual ON manual.id = r.tracker_id \
        LEFT JOIN trackers def ON def.is_default \
        LEFT JOIN trackers tr ON tr.id = CASE WHEN r.use_default_tracker THEN def.id \
            ELSE manual.id END \
        WHERE r.name = ANY($1::TEXT[])";
    for row in rows(db, sql, vec![text_array(repos)]).await? {
        let repo: String = get(&row, "repo_name")?;
        let tracker = tracker_row_from(&row, "tracker_")?;
        let destination: Option<String> = get(&row, "repo_destination")?;
        let uses_default: bool = get(&row, "repo_uses_default")?;
        let forge_kind: Option<String> = get(&row, "forge_kind")?;
        let forge_address: Option<String> = get(&row, "forge_address")?;
        let forge = match (forge_kind, forge_address) {
            (Some(kind), Some(address)) => {
                let kind =
                    ForgeKind::from_wire(&kind).ok_or_else(|| DbError::UnusableStoredValue {
                        column: "repos.forge_kind",
                        what: "a Forge kind",
                        detail: kind,
                    })?;
                Some(RepoForge { kind, address })
            }
            _ => None,
        };
        let _ = assignments.insert(
            repo.clone(),
            RepoAssignment {
                repo,
                tracker,
                destination,
                uses_default,
                forge,
            },
        );
    }
    Ok(assignments)
}

/// The Destination a Tracker and Repo pair resolves to, when one exists.
pub(crate) fn effective_destination(
    tracker: &TrackerRow,
    repo: &str,
    repo_destination: Option<String>,
) -> Option<String> {
    repo_destination
        .or_else(|| tracker.default_destination.clone())
        .or_else(|| tracker.kind.is_forge().then(|| repo.to_owned()))
}

/// Resolves one Repo to its Tracker and Destination, creating the default
/// GitHub Tracker when the Repo uses the default and none exists yet.
///
/// # Errors
///
/// Returns [`ResolveAssignmentError::Refused`] when the Repo does not exist,
/// uses no Tracker or has no Destination for its plugin Tracker, and
/// [`ResolveAssignmentError::Database`] when a statement fails.
pub async fn resolve_assignment(
    db: &impl ConnectionTrait,
    repo: &str,
    now: DateTime<Utc>,
) -> Result<(TrackerRow, String), ResolveAssignmentError> {
    let mut assignments = assignments_for_repos(db, &[repo.to_owned()]).await?;
    let Some(assignment) = assignments.remove(repo) else {
        return Err(AssignmentError::RepoNotFound(repo.to_owned()).into());
    };
    match (assignment.tracker, assignment.uses_default) {
        (Some(tracker), _) => {
            let destination = effective_destination(&tracker, repo, assignment.destination)
                .ok_or(AssignmentError::MissingDestination)?;
            Ok((tracker, destination))
        }
        (None, true) => {
            let tracker = ensure_default_row(db, now).await?;
            let destination = effective_destination(&tracker, repo, assignment.destination)
                .ok_or(AssignmentError::MissingDestination)?;
            Ok((tracker, destination))
        }
        (None, false) => Err(AssignmentError::NoTracker.into()),
    }
}

/// Records a Tracker's last accepted batch.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn mark_tracker_success(
    db: &impl ConnectionTrait,
    id: i32,
    at: DateTime<Utc>,
) -> Result<(), DbError> {
    db.execute_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "UPDATE trackers SET last_success_at = $2, last_error = NULL, updated_at = $2 WHERE id = $1",
        [Value::from(id), Value::from(at)],
    ))
    .await?;
    Ok(())
}

/// Records a Tracker's last failed batch.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn mark_tracker_error(
    db: &impl ConnectionTrait,
    id: i32,
    at: DateTime<Utc>,
    error: &str,
) -> Result<(), DbError> {
    db.execute_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "UPDATE trackers SET last_error_at = $2, last_error = $3, updated_at = $2 WHERE id = $1",
        [Value::from(id), Value::from(at), Value::from(error)],
    ))
    .await?;
    Ok(())
}
