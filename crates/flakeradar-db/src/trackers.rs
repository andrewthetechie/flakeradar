//! Tracker rows and Repo assignment: who files a Repo's issues and where.
//!
//! A Repo uses the default Tracker, a named Tracker or none, and its effective
//! Destination is the Repo's own, else the Tracker's default, else its own name
//! on a Forge. `TrackerRow` carries no credential: the sealed columns are read
//! only by the server's registry, so a DTO or log line can never print them.
//!
//! The migration creates a default GitHub Tracker only when legacy issues exist.
//! Only an admin creates or changes Trackers.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use flakeradar_core::tracker::{ForgeKind, ForgeSource, TrackerKind};
use sea_orm::{ConnectionTrait, DbErr, Value};

use crate::error::DbError;
use crate::sql::{get, one, optional_timestamp, rows, text_array};

/// The sealed credential columns of one Tracker.
///
/// Debug prints no part of the sealed bytes, so a log line cannot expose them.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedCredential {
    /// The id of the key that sealed the credential.
    pub key_id: String,
    /// The AES-GCM nonce.
    pub nonce: Vec<u8>,
    /// The AES-GCM ciphertext.
    pub ciphertext: Vec<u8>,
}

impl std::fmt::Debug for SealedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SealedCredential(..)")
    }
}

/// The fields needed to insert a Tracker.
#[derive(Debug, Clone)]
pub struct NewTracker {
    /// The Tracker's name.
    pub name: String,
    /// The Tracker's kind.
    pub kind: TrackerKind,
    /// The Tracker's address.
    pub address: String,
    /// The issue label.
    pub issue_label: String,
    /// The declined label.
    pub declined_label: String,
    /// The default Destination.
    pub default_destination: Option<String>,
    /// Whether the Tracker is enabled.
    pub enabled: bool,
    /// Whether the Tracker is the default.
    pub is_default: bool,
    /// The sealed credential, when one is stored.
    pub credential: Option<SealedCredential>,
}

/// The fields a Tracker update may change.
#[derive(Debug, Clone, Default)]
pub struct TrackerPatch {
    /// A new name.
    pub name: Option<String>,
    /// A new kind.
    pub kind: Option<TrackerKind>,
    /// A new address.
    pub address: Option<String>,
    /// A new issue label.
    pub issue_label: Option<String>,
    /// A new declined label.
    pub declined_label: Option<String>,
    /// A new default Destination.
    pub default_destination: Option<Option<String>>,
    /// A new enabled flag.
    pub enabled: Option<bool>,
    /// A new default flag.
    pub is_default: Option<bool>,
}

/// What one Tracker update changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerUpdate {
    /// The updated Tracker row.
    pub row: TrackerRow,
    /// Whether the update deleted the sealed credential.
    pub credential_cleared: bool,
}

/// The Repo's choice of Tracker and Destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoAssignmentChoice {
    /// Whether the Repo uses the default Tracker.
    pub use_default_tracker: bool,
    /// The named Tracker, when the Repo uses one.
    pub tracker_id: Option<i32>,
    /// The Repo's own Destination override.
    pub destination: Option<String>,
}

/// A refusal from a Tracker write.
#[derive(Debug, thiserror::Error)]
pub enum TrackerError {
    /// The named Tracker or Repo does not exist.
    #[error("{0}")]
    NotFound(String),
    /// Another Tracker already has that name.
    #[error("{0}")]
    DuplicateName(String),
    /// A statement failed.
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<DbErr> for TrackerError {
    fn from(error: DbErr) -> Self {
        let text = error.to_string();
        if text.contains("uq_trackers_name") {
            return Self::DuplicateName("a Tracker with that name already exists".to_owned());
        }
        if text.contains("uq_trackers_default") {
            return Self::DuplicateName(
                "another Tracker became the default at the same time; read the list and retry"
                    .to_owned(),
            );
        }
        Self::Database(DbError::Database(error))
    }
}

/// How many live links and assigned Repos a Tracker has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackerCounts {
    /// Active Issue links (not remembered closes).
    pub live_links: i64,
    /// Repos that name this Tracker explicitly.
    pub assigned_repos: i64,
    /// Whether a sealed credential is stored.
    pub has_credential: bool,
}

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

impl TrackerRow {
    /// The web address issue URLs use, without a trailing slash.
    ///
    /// A Tracker address is the web base, and the REST base is derived from it.
    /// One trailing `/api/v3`, `/api/v4` or `/api/v1` is removed from an
    /// address that includes it, including under a subpath.
    #[must_use]
    pub fn web_base(&self) -> String {
        web_base_from_address(&self.address)
    }
}

/// The web base of a Tracker address, without a trailing slash or REST suffix.
fn web_base_from_address(address: &str) -> String {
    let address = address.trim_end_matches('/');
    if address.eq_ignore_ascii_case("https://github.com") {
        return "https://github.com".to_owned();
    }
    for suffix in ["/api/v3", "/api/v4", "/api/v1"] {
        if let Some(base) = address.strip_suffix(suffix) {
            return base.to_owned();
        }
    }
    address.to_owned()
}

/// The exact bare Forge address migration 0012 wrote for existing Repos.
const LEGACY_GITHUB_FORGE: &str = "github.com";

/// Canonicalizes the legacy bare `github.com` Forge address.
///
/// Other bare hosts stay as they are stored, so the canonicalization never
/// guesses a scheme for a value that the migration did not write.
fn canonical_forge_address(address: String) -> String {
    if address == LEGACY_GITHUB_FORGE {
        "https://github.com".to_owned()
    } else {
        address
    }
}

/// A Repo's Forge, when one is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoForge {
    /// The Forge kind.
    pub kind: ForgeKind,
    /// The Forge web address, such as `https://github.com`.
    pub address: String,
}

/// The Forge a Repo's source links use, with its web base and origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSourceForge {
    /// The Forge kind.
    pub kind: ForgeKind,
    /// The Forge web base, without a trailing slash.
    pub base: String,
    /// Where this effective Forge came from.
    pub source: ForgeSource,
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
    /// The Forge the newest JUnit upload named, when one did.
    pub upload_forge: Option<RepoForge>,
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
    /// No default Tracker exists for a Repo that uses the default.
    #[error("the Repo uses the default Tracker and none is set")]
    NoDefaultTracker,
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

/// One Tracker's health as the banner and metric read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerHealth {
    /// The Tracker's name.
    pub name: String,
    /// Whether the Tracker is enabled.
    pub enabled: bool,
    /// Whether an enabled Tracker has a recorded error.
    pub failing: bool,
}

/// Reads every Tracker's name, enabled flag and failing state.
///
/// The single SQL predicate for failing is `enabled AND last_error IS NOT NULL`,
/// shared by the admin banner and the Prometheus gauge, so disabling a Tracker
/// clears it from both at once.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn tracker_health(db: &impl ConnectionTrait) -> Result<Vec<TrackerHealth>, DbError> {
    let sql = "SELECT name, enabled, (enabled AND last_error IS NOT NULL) AS failing \
        FROM trackers ORDER BY name, id";
    let mut health = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        health.push(TrackerHealth {
            name: get(&row, "name")?,
            enabled: get(&row, "enabled")?,
            failing: get(&row, "failing")?,
        });
    }
    Ok(health)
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
#[tracing::instrument(target = "flakeradar_otel", name = "list trackers", skip_all, fields(db.operation.name = "list trackers"))]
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
#[tracing::instrument(target = "flakeradar_otel", name = "tracker row", skip_all, fields(db.operation.name = "tracker row"))]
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

/// One Tracker by id, locked for update inside the caller's transaction.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "tracker row for update", skip_all, fields(db.operation.name = "tracker row for update"))]
pub async fn tracker_row_for_update(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<TrackerRow>, DbError> {
    let sql = "SELECT id AS tracker_id, name AS tracker_name, kind AS tracker_kind, \
        address AS tracker_address, issue_label AS tracker_issue_label, \
        declined_label AS tracker_declined_label, \
        default_destination AS tracker_default_destination, enabled AS tracker_enabled, \
        is_default AS tracker_is_default, last_success_at AS tracker_last_success_at, \
        last_error_at AS tracker_last_error_at, last_error AS tracker_last_error \
        FROM trackers WHERE id = $1 FOR UPDATE";
    let row = one(db, sql, vec![Value::from(id)]).await?;
    match row {
        Some(row) => {
            let id: i32 = get(&row, "tracker_id")?;
            tracker_row_fields(&row, "tracker_", id).map(Some)
        }
        None => Ok(None),
    }
}

/// Every Tracker with its live-link and assigned-Repo counts, ordered by id.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails, or
/// [`DbError::UnusableStoredValue`] for an unknown stored kind.
#[tracing::instrument(target = "flakeradar_otel", name = "list trackers with counts", skip_all, fields(db.operation.name = "list trackers with counts"))]
pub async fn list_trackers_with_counts(
    db: &impl ConnectionTrait,
) -> Result<Vec<(TrackerRow, TrackerCounts)>, DbError> {
    let sql = "SELECT id AS tracker_id, name AS tracker_name, kind AS tracker_kind, \
        address AS tracker_address, issue_label AS tracker_issue_label, \
        declined_label AS tracker_declined_label, \
        default_destination AS tracker_default_destination, enabled AS tracker_enabled, \
        is_default AS tracker_is_default, last_success_at AS tracker_last_success_at, \
        last_error_at AS tracker_last_error_at, last_error AS tracker_last_error, \
        (SELECT count(*) FROM issue_links il \
          WHERE il.tracker_id = trackers.id AND il.state <> 'closed') AS live_links, \
        (SELECT count(*) FROM repos r WHERE r.tracker_id = trackers.id) AS assigned_repos, \
        credential_key_id IS NOT NULL AS has_credential \
        FROM trackers ORDER BY id";
    let mut found = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        let id: i32 = get(&row, "tracker_id")?;
        let tracker = tracker_row_fields(&row, "tracker_", id)?;
        let counts = TrackerCounts {
            live_links: get(&row, "live_links")?,
            assigned_repos: get(&row, "assigned_repos")?,
            has_credential: get(&row, "has_credential")?,
        };
        found.push((tracker, counts));
    }
    Ok(found)
}

/// Every Tracker with its counts and sealed credential, ordered by id.
///
/// The admin list reads this once instead of one credential statement per
/// Tracker.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails, or
/// [`DbError::UnusableStoredValue`] for an unknown stored kind.
#[tracing::instrument(target = "flakeradar_otel", name = "list trackers for admin", skip_all, fields(db.operation.name = "list trackers for admin"))]
pub async fn list_trackers_for_admin(
    db: &impl ConnectionTrait,
) -> Result<Vec<(TrackerRow, TrackerCounts, Option<SealedCredential>)>, DbError> {
    let sql = "SELECT id AS tracker_id, name AS tracker_name, kind AS tracker_kind, \
        address AS tracker_address, issue_label AS tracker_issue_label, \
        declined_label AS tracker_declined_label, \
        default_destination AS tracker_default_destination, enabled AS tracker_enabled, \
        is_default AS tracker_is_default, last_success_at AS tracker_last_success_at, \
        last_error_at AS tracker_last_error_at, last_error AS tracker_last_error, \
        (SELECT count(*) FROM issue_links il \
          WHERE il.tracker_id = trackers.id AND il.state <> 'closed') AS live_links, \
        (SELECT count(*) FROM repos r WHERE r.tracker_id = trackers.id) AS assigned_repos, \
        credential_key_id IS NOT NULL AS has_credential, \
        credential_key_id, credential_nonce, credential_ciphertext \
        FROM trackers ORDER BY id";
    let mut found = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        let id: i32 = get(&row, "tracker_id")?;
        let tracker = tracker_row_fields(&row, "tracker_", id)?;
        let counts = TrackerCounts {
            live_links: get(&row, "live_links")?,
            assigned_repos: get(&row, "assigned_repos")?,
            has_credential: get(&row, "has_credential")?,
        };
        let key_id: Option<String> = get(&row, "credential_key_id")?;
        let nonce: Option<Vec<u8>> = get(&row, "credential_nonce")?;
        let ciphertext: Option<Vec<u8>> = get(&row, "credential_ciphertext")?;
        let credential = match (key_id, nonce, ciphertext) {
            (Some(key_id), Some(nonce), Some(ciphertext)) => Some(SealedCredential {
                key_id,
                nonce,
                ciphertext,
            }),
            _ => None,
        };
        found.push((tracker, counts, credential));
    }
    Ok(found)
}

/// One Tracker with its counts and sealed credential, or `None` when absent.
///
/// The admin detail reads this in one statement so its counts and credential
/// state describe the same row.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails, or
/// [`DbError::UnusableStoredValue`] for an unknown stored kind.
#[tracing::instrument(target = "flakeradar_otel", name = "tracker for admin", skip_all, fields(db.operation.name = "tracker for admin"))]
pub async fn tracker_for_admin(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<(TrackerRow, TrackerCounts, Option<SealedCredential>)>, DbError> {
    let sql = "SELECT id AS tracker_id, name AS tracker_name, kind AS tracker_kind, \
        address AS tracker_address, issue_label AS tracker_issue_label, \
        declined_label AS tracker_declined_label, \
        default_destination AS tracker_default_destination, enabled AS tracker_enabled, \
        is_default AS tracker_is_default, last_success_at AS tracker_last_success_at, \
        last_error_at AS tracker_last_error_at, last_error AS tracker_last_error, \
        (SELECT count(*) FROM issue_links il \
          WHERE il.tracker_id = trackers.id AND il.state <> 'closed') AS live_links, \
        (SELECT count(*) FROM repos r WHERE r.tracker_id = trackers.id) AS assigned_repos, \
        credential_key_id IS NOT NULL AS has_credential, \
        credential_key_id, credential_nonce, credential_ciphertext \
        FROM trackers WHERE id = $1";
    let Some(row) = one(db, sql.to_owned(), vec![Value::from(id)]).await? else {
        return Ok(None);
    };
    let id: i32 = get(&row, "tracker_id")?;
    let tracker = tracker_row_fields(&row, "tracker_", id)?;
    let counts = TrackerCounts {
        live_links: get(&row, "live_links")?,
        assigned_repos: get(&row, "assigned_repos")?,
        has_credential: get(&row, "has_credential")?,
    };
    let key_id: Option<String> = get(&row, "credential_key_id")?;
    let nonce: Option<Vec<u8>> = get(&row, "credential_nonce")?;
    let ciphertext: Option<Vec<u8>> = get(&row, "credential_ciphertext")?;
    let credential = match (key_id, nonce, ciphertext) {
        (Some(key_id), Some(nonce), Some(ciphertext)) => Some(SealedCredential {
            key_id,
            nonce,
            ciphertext,
        }),
        _ => None,
    };
    Ok(Some((tracker, counts, credential)))
}

/// Every Tracker with its sealed credential, ordered by id.
///
/// The registry reads this once per batch instead of one credential statement
/// per Tracker.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails, or
/// [`DbError::UnusableStoredValue`] for an unknown stored kind.
#[tracing::instrument(target = "flakeradar_otel", name = "list trackers with credentials", skip_all, fields(db.operation.name = "list trackers with credentials"))]
pub async fn list_trackers_with_credentials(
    db: &impl ConnectionTrait,
) -> Result<Vec<(TrackerRow, Option<SealedCredential>)>, DbError> {
    let sql = "SELECT id AS tracker_id, name AS tracker_name, kind AS tracker_kind, \
        address AS tracker_address, issue_label AS tracker_issue_label, \
        declined_label AS tracker_declined_label, \
        default_destination AS tracker_default_destination, enabled AS tracker_enabled, \
        is_default AS tracker_is_default, last_success_at AS tracker_last_success_at, \
        last_error_at AS tracker_last_error_at, last_error AS tracker_last_error, \
        credential_key_id, credential_nonce, credential_ciphertext \
        FROM trackers ORDER BY id";
    let mut found = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        let id: i32 = get(&row, "tracker_id")?;
        let tracker = tracker_row_fields(&row, "tracker_", id)?;
        let key_id: Option<String> = get(&row, "credential_key_id")?;
        let nonce: Option<Vec<u8>> = get(&row, "credential_nonce")?;
        let ciphertext: Option<Vec<u8>> = get(&row, "credential_ciphertext")?;
        let credential = match (key_id, nonce, ciphertext) {
            (Some(key_id), Some(nonce), Some(ciphertext)) => Some(SealedCredential {
                key_id,
                nonce,
                ciphertext,
            }),
            _ => None,
        };
        found.push((tracker, credential));
    }
    Ok(found)
}

/// The credential columns of one Tracker, or `None` when it has no credential.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "tracker credential", skip_all, fields(db.operation.name = "tracker credential"))]
pub async fn tracker_credential(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<SealedCredential>, DbError> {
    let sql = "SELECT credential_key_id, credential_nonce, credential_ciphertext \
        FROM trackers WHERE id = $1";
    let Some(row) = one(db, sql.to_owned(), vec![Value::from(id)]).await? else {
        return Ok(None);
    };
    let key_id: Option<String> = get(&row, "credential_key_id")?;
    let nonce: Option<Vec<u8>> = get(&row, "credential_nonce")?;
    let ciphertext: Option<Vec<u8>> = get(&row, "credential_ciphertext")?;
    Ok(match (key_id, nonce, ciphertext) {
        (Some(key_id), Some(nonce), Some(ciphertext)) => Some(SealedCredential {
            key_id,
            nonce,
            ciphertext,
        }),
        _ => None,
    })
}

/// Reserves the next Tracker id inside the caller's transaction.
///
/// The id is needed to bind a sealed credential to its row before insert.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the sequence cannot be read.
#[tracing::instrument(target = "flakeradar_otel", name = "reserve tracker id", skip_all, fields(db.operation.name = "reserve tracker id"))]
pub async fn reserve_tracker_id(db: &impl ConnectionTrait) -> Result<i32, DbError> {
    let row = one(
        db,
        "SELECT nextval(pg_get_serial_sequence('trackers', 'id'))::integer AS id".to_owned(),
        Vec::new(),
    )
    .await?
    .ok_or_else(|| {
        DbError::Database(DbErr::RecordNotFound(
            "the Tracker id sequence answered no row".to_owned(),
        ))
    })?;
    get(&row, "id")
}

/// Inserts one Tracker with `id`, inside the caller's transaction.
///
/// The default switch and the insert commit or roll back together with the
/// caller's transaction.
///
/// # Errors
///
/// Returns [`TrackerError::DuplicateName`] for a taken name and
/// [`TrackerError::Database`] for a failed statement.
#[tracing::instrument(target = "flakeradar_otel", name = "insert tracker", skip_all, fields(db.operation.name = "insert tracker"))]
pub async fn insert_tracker(
    db: &impl ConnectionTrait,
    id: i32,
    new: &NewTracker,
    now: DateTime<Utc>,
) -> Result<TrackerRow, TrackerError> {
    let (key_id, nonce, ciphertext) = match &new.credential {
        Some(credential) => (
            Some(credential.key_id.clone()),
            Some(credential.nonce.clone()),
            Some(credential.ciphertext.clone()),
        ),
        None => (None, None, None),
    };
    if new.is_default {
        db.execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE trackers SET is_default = false, updated_at = $1 WHERE is_default",
            [Value::from(now)],
        ))
        .await?;
    }
    let sql = "INSERT INTO trackers (id, name, kind, address, issue_label, declined_label, \
        default_destination, enabled, is_default, credential_key_id, credential_nonce, \
        credential_ciphertext, created_at, updated_at) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13)";
    db.execute_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        sql,
        [
            Value::from(id),
            Value::from(new.name.clone()),
            Value::from(new.kind.as_str().to_owned()),
            Value::from(new.address.clone()),
            Value::from(new.issue_label.clone()),
            Value::from(new.declined_label.clone()),
            new.default_destination
                .clone()
                .map_or(Value::String(None), Value::from),
            Value::from(new.enabled),
            Value::from(new.is_default),
            key_id.map_or(Value::String(None), Value::from),
            nonce.map_or(Value::Bytes(None), Value::from),
            ciphertext.map_or(Value::Bytes(None), Value::from),
            Value::from(now),
        ],
    ))
    .await?;
    tracker_row(db, id)
        .await?
        .ok_or_else(|| TrackerError::NotFound("Tracker not found".to_owned()))
}

/// Updates one Tracker, clearing its credential when its address or kind changes.
///
/// Runs inside the caller's transaction: the default switch, the update and the
/// credential clear commit or roll back together. Answers whether the credential
/// was cleared so the caller can audit it.
///
/// # Errors
///
/// Returns [`TrackerError::NotFound`], [`TrackerError::DuplicateName`] or
/// [`TrackerError::Database`].
#[tracing::instrument(target = "flakeradar_otel", name = "update tracker", skip_all, fields(db.operation.name = "update tracker"))]
pub async fn update_tracker(
    db: &impl ConnectionTrait,
    id: i32,
    patch: &TrackerPatch,
    now: DateTime<Utc>,
) -> Result<Option<TrackerUpdate>, TrackerError> {
    let Some(current) = tracker_row_for_update(db, id).await? else {
        return Ok(None);
    };
    let name = patch.name.clone().unwrap_or_else(|| current.name.clone());
    let kind = patch.kind.unwrap_or(current.kind);
    let address = patch
        .address
        .clone()
        .unwrap_or_else(|| current.address.clone());
    let issue_label = patch
        .issue_label
        .clone()
        .unwrap_or_else(|| current.issue_label.clone());
    let declined_label = patch
        .declined_label
        .clone()
        .unwrap_or_else(|| current.declined_label.clone());
    let default_destination = match &patch.default_destination {
        Some(value) => value.clone(),
        None => current.default_destination.clone(),
    };
    let enabled = patch.enabled.unwrap_or(current.enabled);
    let is_default = patch.is_default.unwrap_or(current.is_default);
    let clear = kind != current.kind
        || address.trim_end_matches('/') != current.address.trim_end_matches('/');
    if is_default {
        db.execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE trackers SET is_default = false, updated_at = $2 \
             WHERE is_default AND id <> $1",
            [Value::from(id), Value::from(now)],
        ))
        .await?;
    }
    let sql = if clear {
        "UPDATE trackers SET name = $2, kind = $3, address = $4, issue_label = $5, \
         declined_label = $6, default_destination = $7, enabled = $8, is_default = $9, \
         credential_key_id = NULL, credential_nonce = NULL, credential_ciphertext = NULL, \
         last_error_at = NULL, last_error = NULL, updated_at = $10 WHERE id = $1"
    } else {
        "UPDATE trackers SET name = $2, kind = $3, address = $4, issue_label = $5, \
         declined_label = $6, default_destination = $7, enabled = $8, is_default = $9, \
         updated_at = $10 WHERE id = $1"
    };
    db.execute_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        sql,
        [
            Value::from(id),
            Value::from(name),
            Value::from(kind.as_str().to_owned()),
            Value::from(address),
            Value::from(issue_label),
            Value::from(declined_label),
            default_destination.map_or(Value::String(None), Value::from),
            Value::from(enabled),
            Value::from(is_default),
            Value::from(now),
        ],
    ))
    .await?;
    if clear {
        crate::tracker_write_keys::clear_all_for_tracker(db, id)
            .await
            .map_err(TrackerError::Database)?;
    }
    Ok(tracker_row(db, id).await?.map(|row| TrackerUpdate {
        row,
        credential_cleared: clear,
    }))
}

/// Replaces a Tracker's sealed credential in place, keeping its id and links.
///
/// # Errors
///
/// Returns [`TrackerError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "replace tracker credential", skip_all, fields(db.operation.name = "replace tracker credential"))]
pub async fn replace_tracker_credential(
    db: &impl ConnectionTrait,
    id: i32,
    sealed: &SealedCredential,
    now: DateTime<Utc>,
) -> Result<bool, TrackerError> {
    let done = db
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE trackers SET credential_key_id = $2, credential_nonce = $3, \
             credential_ciphertext = $4, last_error_at = NULL, last_error = NULL, \
             updated_at = $5 WHERE id = $1",
            [
                Value::from(id),
                Value::from(sealed.key_id.clone()),
                Value::from(sealed.nonce.clone()),
                Value::from(sealed.ciphertext.clone()),
                Value::from(now),
            ],
        ))
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Sets one Tracker's enabled flag.
///
/// # Errors
///
/// Returns [`TrackerError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "set tracker enabled", skip_all, fields(db.operation.name = "set tracker enabled"))]
pub async fn set_tracker_enabled(
    db: &impl ConnectionTrait,
    id: i32,
    enabled: bool,
    now: DateTime<Utc>,
) -> Result<Option<TrackerRow>, TrackerError> {
    db.execute_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "UPDATE trackers SET enabled = $2, updated_at = $3 WHERE id = $1",
        [Value::from(id), Value::from(enabled), Value::from(now)],
    ))
    .await?;
    Ok(tracker_row(db, id).await?)
}

/// The live-link and assigned-Repo counts of one Tracker.
///
/// # Errors
///
/// Returns [`TrackerError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "tracker counts", skip_all, fields(db.operation.name = "tracker counts"))]
pub async fn tracker_counts(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<TrackerCounts>, TrackerError> {
    let sql = "SELECT \
        (SELECT count(*) FROM issue_links il \
          WHERE il.tracker_id = trackers.id AND il.state <> 'closed') AS live_links, \
        (SELECT count(*) FROM repos r WHERE r.tracker_id = trackers.id) AS assigned_repos, \
        credential_key_id IS NOT NULL AS has_credential \
        FROM trackers WHERE id = $1";
    let Some(row) = one(db, sql.to_owned(), vec![Value::from(id)]).await? else {
        return Ok(None);
    };
    Ok(Some(TrackerCounts {
        assigned_repos: get(&row, "assigned_repos")?,
        live_links: get(&row, "live_links")?,
        has_credential: get(&row, "has_credential")?,
    }))
}

/// Deletes one Tracker; its links, remembered closes and default flag cascade.
///
/// # Errors
///
/// Returns [`TrackerError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "delete tracker", skip_all, fields(db.operation.name = "delete tracker"))]
pub async fn delete_tracker(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<TrackerRow>, TrackerError> {
    let Some(current) = tracker_row_for_update(db, id).await? else {
        return Ok(None);
    };
    db.execute_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "DELETE FROM trackers WHERE id = $1",
        [Value::from(id)],
    ))
    .await?;
    Ok(Some(current))
}

/// The Repo assignments for `repos`, keyed by Repo name.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "assignments for repos", skip_all, fields(db.operation.name = "assignments for repos"))]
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
        r.upload_forge_kind, r.upload_forge_address, \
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
        let assignment = assignment_from_row(&row)?;
        let _ = assignments.insert(assignment.repo.clone(), assignment);
    }
    Ok(assignments)
}

/// Reads one assignment row selected with the tracker columns prefixed `tracker_`.
fn assignment_from_row(row: &sea_orm::QueryResult) -> Result<RepoAssignment, DbError> {
    let repo: String = get(row, "repo_name")?;
    let tracker = tracker_row_from(row, "tracker_")?;
    let destination: Option<String> = get(row, "repo_destination")?;
    let uses_default: bool = get(row, "repo_uses_default")?;
    let forge_kind: Option<String> = get(row, "forge_kind")?;
    let forge_address: Option<String> = get(row, "forge_address")?;
    let forge = match (forge_kind, forge_address) {
        (Some(kind), Some(address)) => {
            let kind = ForgeKind::from_wire(&kind).ok_or_else(|| DbError::UnusableStoredValue {
                column: "repos.forge_kind",
                what: "a Forge kind",
                detail: kind,
            })?;
            Some(RepoForge {
                kind,
                address: canonical_forge_address(address),
            })
        }
        _ => None,
    };
    let upload_forge_kind: Option<String> = get(row, "upload_forge_kind")?;
    let upload_forge_address: Option<String> = get(row, "upload_forge_address")?;
    let upload_forge = match (upload_forge_kind, upload_forge_address) {
        (Some(kind), Some(address)) => {
            let kind = ForgeKind::from_wire(&kind).ok_or_else(|| DbError::UnusableStoredValue {
                column: "repos.upload_forge_kind",
                what: "a Forge kind",
                detail: kind,
            })?;
            Some(RepoForge {
                kind,
                address: canonical_forge_address(address),
            })
        }
        _ => None,
    };
    Ok(RepoAssignment {
        repo,
        tracker,
        destination,
        uses_default,
        forge,
        upload_forge,
    })
}

/// The Destination a Tracker and Repo pair resolves to, when one exists.
#[must_use]
pub fn effective_destination(
    tracker: &TrackerRow,
    repo: &str,
    repo_destination: Option<String>,
) -> Option<String> {
    repo_destination
        .or_else(|| tracker.default_destination.clone())
        .or_else(|| tracker.kind.is_forge().then(|| repo.to_owned()))
}

/// Resolves one Repo to its Tracker and Destination.
///
/// # Errors
///
/// Returns [`ResolveAssignmentError::Refused`] when the Repo does not exist,
/// uses no Tracker, uses the default Tracker and none exists
/// ([`AssignmentError::NoDefaultTracker`]) or has no Destination for its plugin
/// Tracker, and [`ResolveAssignmentError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "resolve assignment", skip_all, fields(db.operation.name = "resolve assignment"))]
pub async fn resolve_assignment(
    db: &impl ConnectionTrait,
    repo: &str,
    _now: DateTime<Utc>,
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
        (None, true) => Err(AssignmentError::NoDefaultTracker.into()),
        (None, false) => Err(AssignmentError::NoTracker.into()),
    }
}

/// Every Repo's assignment, ordered by Repo name.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "repo assignments", skip_all, fields(db.operation.name = "repo assignments"))]
pub async fn repo_assignments_all(
    db: &impl ConnectionTrait,
) -> Result<Vec<RepoAssignment>, DbError> {
    let sql = "SELECT r.name AS repo_name, r.destination AS repo_destination, \
        r.use_default_tracker AS repo_uses_default, r.forge_kind, r.forge_address, \
        r.upload_forge_kind, r.upload_forge_address, \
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
        ORDER BY r.name";
    let mut found = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        found.push(assignment_from_row(&row)?);
    }
    Ok(found)
}

/// Writes one Repo's Tracker and Destination choice.
///
/// # Errors
///
/// Returns [`TrackerError::NotFound`] for a missing Repo or named Tracker, and
/// [`TrackerError::Database`] for a failed statement or refused combination.
#[tracing::instrument(target = "flakeradar_otel", name = "assign repo", skip_all, fields(db.operation.name = "assign repo"))]
pub async fn assign_repo(
    db: &impl ConnectionTrait,
    repo: &str,
    choice: &RepoAssignmentChoice,
    _now: DateTime<Utc>,
) -> Result<RepoAssignment, TrackerError> {
    if let Some(tracker_id) = choice.tracker_id
        && tracker_row(db, tracker_id).await?.is_none()
    {
        return Err(TrackerError::NotFound("Tracker not found".to_owned()));
    }
    let done = db
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE repos SET use_default_tracker = $2, tracker_id = $3, destination = $4 \
             WHERE name = $1",
            [
                Value::from(repo.to_owned()),
                Value::from(choice.use_default_tracker),
                choice.tracker_id.map_or(Value::Int(None), Value::from),
                choice
                    .destination
                    .clone()
                    .map_or(Value::String(None), Value::from),
            ],
        ))
        .await?;
    if done.rows_affected() == 0 {
        return Err(TrackerError::NotFound(format!("Repo {repo} not found")));
    }
    let mut assignments = assignments_for_repos(db, &[repo.to_owned()]).await?;
    assignments
        .remove(repo)
        .ok_or_else(|| TrackerError::NotFound(format!("Repo {repo} not found")))
}

/// Writes one Repo's manual Forge, or clears it when `forge` is `None`.
///
/// # Errors
///
/// Returns [`TrackerError::NotFound`] for a missing Repo and
/// [`TrackerError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "set repo forge", skip_all, fields(db.operation.name = "set repo forge"))]
pub async fn set_repo_forge(
    db: &impl ConnectionTrait,
    repo: &str,
    forge: Option<&RepoForge>,
) -> Result<(), TrackerError> {
    let (kind, address) = match forge {
        Some(forge) => (
            Some(forge.kind.as_str().to_owned()),
            Some(forge.address.clone()),
        ),
        None => (None, None),
    };
    let done = db
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE repos SET forge_kind = $2, forge_address = $3 WHERE name = $1",
            [
                Value::from(repo.to_owned()),
                kind.map_or(Value::String(None), Value::from),
                address.map_or(Value::String(None), Value::from),
            ],
        ))
        .await?;
    if done.rows_affected() == 0 {
        return Err(TrackerError::NotFound(format!("Repo {repo} not found")));
    }
    Ok(())
}

/// Clears one Repo's upload Forge pair.
///
/// # Errors
///
/// Returns [`TrackerError::NotFound`] for a missing Repo and
/// [`TrackerError::Database`] when the statement fails.
pub async fn clear_repo_upload_forge(
    db: &impl ConnectionTrait,
    repo: &str,
) -> Result<(), TrackerError> {
    let done = db
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE repos SET upload_forge_kind = NULL, upload_forge_address = NULL \
             WHERE name = $1",
            [Value::from(repo.to_owned())],
        ))
        .await?;
    if done.rows_affected() == 0 {
        return Err(TrackerError::NotFound(format!("Repo {repo} not found")));
    }
    Ok(())
}

/// The Forge each requested Repo's source links use, keyed by Repo name.
///
/// The first known Forge wins: the manual Forge on the Repo, then the Repo's
/// effective Tracker when its kind is a Forge (disabled or not), then the Forge
/// the newest JUnit upload named, then `https://github.com` when a Pipeline of
/// the Repo uses the `github` provider. A plugin Tracker is not a Forge. Repos
/// with no known Forge are omitted.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails, or
/// [`DbError::UnusableStoredValue`] for a stored Forge or Tracker kind this
/// version does not know.
#[tracing::instrument(target = "flakeradar_otel", name = "source forges for repos", skip_all, fields(db.operation.name = "source forges for repos"))]
pub async fn source_forges_for_repos(
    db: &impl ConnectionTrait,
    repos: &[String],
) -> Result<BTreeMap<String, RepoSourceForge>, DbError> {
    let mut forges = BTreeMap::new();
    if repos.is_empty() {
        return Ok(forges);
    }
    let sql = "SELECT r.name AS repo_name, r.forge_kind, r.forge_address, \
        r.upload_forge_kind, r.upload_forge_address, \
        tr.kind AS tracker_kind, tr.address AS tracker_address, \
        EXISTS (SELECT 1 FROM pipelines p WHERE p.repo_id = r.id AND p.provider = 'github') \
            AS has_github_pipeline \
        FROM repos r \
        LEFT JOIN trackers manual ON manual.id = r.tracker_id \
        LEFT JOIN trackers def ON def.is_default \
        LEFT JOIN trackers tr ON tr.id = CASE WHEN r.use_default_tracker THEN def.id \
            ELSE manual.id END \
        WHERE r.name = ANY($1::TEXT[])";
    for row in rows(db, sql, vec![text_array(repos)]).await? {
        let repo: String = get(&row, "repo_name")?;
        let manual_kind: Option<String> = get(&row, "forge_kind")?;
        let manual_address: Option<String> = get(&row, "forge_address")?;
        let upload_kind: Option<String> = get(&row, "upload_forge_kind")?;
        let upload_address: Option<String> = get(&row, "upload_forge_address")?;
        let tracker_kind: Option<String> = get(&row, "tracker_kind")?;
        let tracker_address: Option<String> = get(&row, "tracker_address")?;
        let has_github_pipeline: bool = get(&row, "has_github_pipeline")?;

        let forge = if let (Some(kind), Some(address)) = (manual_kind, manual_address) {
            let kind = ForgeKind::from_wire(&kind).ok_or_else(|| DbError::UnusableStoredValue {
                column: "repos.forge_kind",
                what: "a Forge kind",
                detail: kind,
            })?;
            Some(RepoSourceForge {
                kind,
                base: canonical_forge_address(address),
                source: ForgeSource::Manual,
            })
        } else {
            let from_tracker = match tracker_kind {
                Some(kind) => {
                    let kind = TrackerKind::from_wire(&kind).ok_or_else(|| {
                        DbError::UnusableStoredValue {
                            column: "trackers.kind",
                            what: "a Tracker kind",
                            detail: kind,
                        }
                    })?;
                    forge_kind_of(kind).and_then(|kind| {
                        tracker_address.map(|address| RepoSourceForge {
                            kind,
                            base: web_base_from_address(&address),
                            source: ForgeSource::Tracker,
                        })
                    })
                }
                None => None,
            };
            if from_tracker.is_some() {
                from_tracker
            } else {
                let from_upload = match (upload_kind, upload_address) {
                    (Some(kind), Some(address)) => {
                        let kind = ForgeKind::from_wire(&kind).ok_or_else(|| {
                            DbError::UnusableStoredValue {
                                column: "repos.upload_forge_kind",
                                what: "a Forge kind",
                                detail: kind,
                            }
                        })?;
                        Some(RepoSourceForge {
                            kind,
                            base: canonical_forge_address(address),
                            source: ForgeSource::Upload,
                        })
                    }
                    _ => None,
                };
                from_upload.or_else(|| {
                    has_github_pipeline.then(|| RepoSourceForge {
                        kind: ForgeKind::GitHub,
                        base: "https://github.com".to_owned(),
                        source: ForgeSource::Pipeline,
                    })
                })
            }
        };
        if let Some(forge) = forge {
            let _ = forges.insert(repo, forge);
        }
    }
    Ok(forges)
}

/// The Forge one Repo's source links use, when one is known.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails, or
/// [`DbError::UnusableStoredValue`] for a stored Forge or Tracker kind this
/// version does not know.
#[tracing::instrument(target = "flakeradar_otel", name = "source forge for repo", skip_all, fields(db.operation.name = "source forge for repo"))]
pub async fn source_forge_for_repo(
    db: &impl ConnectionTrait,
    repo: &str,
) -> Result<Option<RepoSourceForge>, DbError> {
    Ok(source_forges_for_repos(db, &[repo.to_owned()])
        .await?
        .remove(repo))
}

/// Maps a Tracker kind to its Forge kind, or `None` for a plugin.
fn forge_kind_of(kind: TrackerKind) -> Option<ForgeKind> {
    match kind {
        TrackerKind::GitHub => Some(ForgeKind::GitHub),
        TrackerKind::GitLab => Some(ForgeKind::GitLab),
        TrackerKind::Forgejo => Some(ForgeKind::Forgejo),
        TrackerKind::Plugin => None,
    }
}

/// Records a Tracker's last accepted batch.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "mark tracker success", skip_all, fields(db.operation.name = "mark tracker success"))]
pub async fn mark_tracker_success(
    db: &impl ConnectionTrait,
    id: i32,
    at: DateTime<Utc>,
) -> Result<(), DbError> {
    db.execute_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "UPDATE trackers SET last_success_at = $2, last_error_at = NULL, last_error = NULL, \
         updated_at = $2 WHERE id = $1",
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
#[tracing::instrument(target = "flakeradar_otel", name = "mark tracker error", skip_all, fields(db.operation.name = "mark tracker error"))]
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
