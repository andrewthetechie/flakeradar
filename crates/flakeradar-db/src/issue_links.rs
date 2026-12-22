//! Issue links: the GitHub issue a Test or Job points at.
//!
//! This module owns the seven `github_issue_*` columns of both linkable tables:
//! `github_issue_number`, `github_issue_filed`, `github_issue_checked_at`,
//! `github_issue_closed`, `github_issue_fixed_noted_at`,
//! `github_issue_last_closed_number` and `github_issue_last_closed_at`. The REST
//! routes and the MCP tools link and unlink the pair, the GitHub filer stores a
//! number it just filed, and the issue-state sync takes its rotation list from
//! [`linked_for_check`]. A linked entity is treated exactly like a filed one:
//! the filer skips it, and the sync clears the link when the issue closes as
//! completed — remembering the number it cleared and when it saw the close — or
//! is gone, which it never remembers.
//!
//! The rescore owns the streaks, but one of their effects lands on a column this
//! module owns: a batch carries the fixed-note reset as a flag, and applies it
//! through the `SET` item this module hands it, [`fixed_note_reset`]. That keeps
//! the statement for the reset with the columns it writes. The module likewise
//! answers the filing gate's `unlinked` and the fixed-note gate's
//! `fix_unnoted`, so no caller spells either condition over its own alias, and
//! it answers the reopen window itself through [`reopenable`].
//!
//! The rules live in the engines, once for both targets; only an intended
//! per-target difference is `github_provider_only` (a Job may link an issue only
//! on a GitHub Pipeline), and the table names come from `crate::entity`. Both
//! take the locked entity read, the response shape and the commit from the two
//! shared helpers `lock_or_not_found` and `finish_locked`, which switch on the
//! target only to answer the target's own shape.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use flakeradar_core::{
    auth::{AuditOutcome, Caller, Scope as AccessScope},
    dto::JobOut,
    dto::MAX_ISSUE_NUMBER,
    dto::TestOut,
    helpers::issue_url,
    model::EntityKind,
    text::strip_wire_whitespace,
};
use sea_orm::{ConnectionTrait, DbBackend, Statement, TransactionSession, TransactionTrait, Value};
use serde::Serialize;

use crate::audit::{self, AuditRecord};
use crate::entity::{EntityOut, entity, entity_out, locked_entity_row};
use crate::error::DbError;
use crate::reads::ReadSettings;
use crate::sql::{Fragment, get, one, optional_timestamp, placeholder_list, rows};

/// Whether only a GitHub Pipeline's Job can hold a link (ADR 0008).
const fn github_provider_only(kind: EntityKind) -> bool {
    entity(kind).provider_only
}

/// What a link or unlink answered: the target's own response shape.
///
/// A caller asks for one target and gets that target's row, so the variant is
/// settled by the query that ran and no handler has to guess. `untagged` means the
/// wire is the wrapped DTO exactly: the same `TestOut` or `JobOut` body its
/// leaderboard serves, which is why the routes answer `Json<LinkedOut>` rather than
/// reaching into a variant. `utoipa` still names the concrete body per route.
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

impl From<sea_orm::DbErr> for LinkError {
    fn from(error: sea_orm::DbErr) -> Self {
        Self::Database(DbError::Database(error))
    }
}

/// One row of the sync's rotation list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedIssue {
    /// The Test's or Job's id.
    pub entity_id: i32,
    /// The Repo name the issue lives in.
    pub repo: String,
    /// The stored issue number.
    pub number: i32,
}

/// The columns of the link pair, as a linked row holds them.
#[derive(Debug, Clone, Copy)]
struct LinkState {
    number: Option<i32>,
    checked_at: Option<DateTime<FixedOffset>>,
    closed: bool,
    fixed_noted_at: Option<DateTime<FixedOffset>>,
}

/// The number, url and conflict rules of a link.
fn check_link(
    target: EntityKind,
    current: Option<i32>,
    number: i64,
    repo: &str,
    url: Option<&str>,
    replace: bool,
) -> Result<(), IssueLinkError> {
    if !(1..=MAX_ISSUE_NUMBER).contains(&number) {
        return Err(IssueLinkError::NotLinkable(format!(
            "number must be between 1 and {MAX_ISSUE_NUMBER}"
        )));
    }
    let expected = issue_url(repo, Some(number)).unwrap_or_default();
    if let Some(url) = url {
        let normalized = strip_wire_whitespace(url)
            .trim_end_matches('/')
            .to_lowercase();
        if normalized != expected {
            return Err(IssueLinkError::NotLinkable(format!(
                "url must be {expected}: the issue must be in the {}'s own Repo",
                target.name()
            )));
        }
    }
    if let Some(current) = current
        && i64::from(current) != number
        && !replace
    {
        return Err(IssueLinkError::Conflict(format!(
            "{} already links issue #{current}; pass replace=true to replace it",
            target.name()
        )));
    }
    Ok(())
}

/// Reads the link columns of an already-selected row.
fn link_state(row: &sea_orm::QueryResult) -> Result<LinkState, DbError> {
    let number: Option<i32> = get(row, "github_issue_number")?;
    Ok(LinkState {
        number,
        checked_at: optional_timestamp(row, "checked_at")?.map(|at| at.fixed_offset()),
        closed: get(row, "closed")?,
        fixed_noted_at: optional_timestamp(row, "fixed_noted_at")?.map(|at| at.fixed_offset()),
    })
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

/// Writes one target's link columns.
async fn write_link(
    db: &impl ConnectionTrait,
    target: EntityKind,
    target_id: i64,
    state: LinkState,
) -> Result<(), DbError> {
    let sql = format!(
        "UPDATE {} SET github_issue_number = $2, github_issue_checked_at = $3, \
         github_issue_filed = $4, github_issue_closed = $5, \
         github_issue_fixed_noted_at = $6, \
         github_issue_last_closed_number = NULL, github_issue_last_closed_at = NULL \
         WHERE id = $1",
        entity(target).table
    );
    // A front door linked this one, so FlakeRadar must not close it.
    let filed = state.number.map(|_| false);
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [
            Value::from(target_id),
            Value::from(state.number),
            Value::from(state.checked_at),
            Value::from(filed),
            Value::from(state.closed),
            Value::from(state.fixed_noted_at),
        ],
    ))
    .await?;
    Ok(())
}

/// Opens a transaction and locks one Test's or Job's row.
///
/// An absent row rolls the transaction back and answers
/// [`LinkError::Refused`] wrapping [`IssueLinkError::NotFound`].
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
///
/// An absent row rolls back and answers [`LinkError::Refused`] wrapping
/// [`IssueLinkError::NotFound`]. A failed mapping returns early and the
/// dropped transaction rolls back implicitly.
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

/// Links `number` to one Test or Job: the one link engine.
///
/// Locks the row, applies the number/url/conflict rules, stores the pair and
/// answers the target's response shape.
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
        let audit_target = format!("{}:{target_id}", target.as_str());
        let _ = audit::record(
            db,
            AuditRecord {
                caller,
                ip,
                action: "issue.link",
                repo: Some(&repo),
                target: Some(&audit_target),
                outcome: AuditOutcome::Denied,
                detail: None,
                at: settings.clock.now(),
            },
        )
        .await;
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
    let current = link_state(&row)?;
    if let Err(error) = check_link(target, current.number, number, &repo, url, replace) {
        transaction.rollback().await?;
        return Err(error.into());
    }
    let stored = if current.number == Some(stored_number(number)) {
        // The same number keeps its check stamp: it was just checked.
        current
    } else {
        // A new link is checked first, is FlakeRadar's own for a moment, points
        // at an open issue, and has never been noted.
        LinkState {
            number: Some(stored_number(number)),
            checked_at: None,
            closed: false,
            fixed_noted_at: None,
        }
    };
    write_link(&transaction, target, target_id, stored).await?;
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
    // The answer is the row as it now stands, read under the lock the
    // transaction still holds, so it is never a patched copy of the old one.
    let out = finish_locked(transaction, target, target_id, settings).await?;
    tracing::info!(
        name: "db.issue_link.linked",
        repo = %repo,
        number,
        target = target.as_str(),
        entity_id = target_id,
        previous = ?current.number,
        "linked a GitHub issue"
    );
    Ok(out)
}

/// Removes one Test's or Job's link: the one unlink engine.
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
        let audit_target = format!("{}:{target_id}", target.as_str());
        let _ = audit::record(
            db,
            AuditRecord {
                caller,
                ip,
                action: "issue.unlink",
                repo: Some(&repo),
                target: Some(&audit_target),
                outcome: AuditOutcome::Denied,
                detail: None,
                at: settings.clock.now(),
            },
        )
        .await;
        return Err(IssueLinkError::NotFound(format!("{} not found", target.name())).into());
    }
    let previous = link_state(&row)?.number;
    // Both halves go unconditionally: with no number there is nothing for the
    // rotation to look up, so a stamp left behind only misleads.
    let cleared = LinkState {
        number: None,
        checked_at: None,
        closed: false,
        fixed_noted_at: None,
    };
    write_link(&transaction, target, target_id, cleared).await?;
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
    // The answer is the row as it now stands, read under the lock the
    // transaction still holds, so it is never a patched copy of the old one.
    let out = finish_locked(transaction, target, target_id, settings).await?;
    if let Some(previous) = previous {
        tracing::info!(
            name: "db.issue_link.unlinked",
            repo = %repo,
            number = previous,
            target = target.as_str(),
            entity_id = target_id,
            "unlinked a GitHub issue"
        );
    }
    Ok(out)
}

/// A number the `INTEGER` column can hold.
fn stored_number(number: i64) -> i32 {
    // The range rule above narrowed this to 1..=MAX_ISSUE_NUMBER, and
    // MAX_ISSUE_NUMBER is i32::MAX.
    i32::try_from(number).unwrap_or(i32::MAX)
}

/// This target's linked rows in check order, with their Repo names.
///
/// One statement of the rule the two partial indexes encode: never checked
/// (or just re-linked) first, then least recently checked. No row lock, because
/// the sync is leader-only maintenance.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn linked_for_check(
    db: &impl ConnectionTrait,
    target: EntityKind,
    batch: i64,
) -> Result<Vec<LinkedIssue>, DbError> {
    let d = entity(target);
    let (alias, from) = (d.alias, d.from);
    let sql = format!(
        "SELECT {alias}.id AS id, {alias}.github_issue_number AS number, r.name AS repo_name \
         {from} WHERE {alias}.github_issue_number IS NOT NULL \
         ORDER BY {alias}.github_issue_checked_at ASC NULLS FIRST, {alias}.id LIMIT $1"
    );
    let mut linked = Vec::new();
    for row in rows(db, sql, vec![Value::from(batch)]).await? {
        linked.push(LinkedIssue {
            entity_id: get(&row, "id")?,
            repo: get(&row, "repo_name")?,
            number: get(&row, "number")?,
        });
    }
    Ok(linked)
}

/// Stores the number GitHub just created: the one write of a brand-new link.
///
/// The check stamp is cleared, the link is marked as FlakeRadar's own, the
/// not-planned flag reset and the fixed-note stamp cleared, because a fresh
/// Issue points at an open issue with no comment on it yet.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn store_filed_link(
    db: &impl ConnectionTrait,
    target: EntityKind,
    target_id: i64,
    number: i32,
) -> Result<u64, DbError> {
    let sql = format!(
        "UPDATE {} SET github_issue_number = $2, github_issue_checked_at = NULL, \
         github_issue_filed = TRUE, github_issue_closed = FALSE, \
         github_issue_fixed_noted_at = NULL, \
         github_issue_last_closed_number = NULL, github_issue_last_closed_at = NULL \
         WHERE id = $1",
        entity(target).table
    );
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [Value::from(target_id), Value::from(number)],
        ))
        .await?;
    Ok(result.rows_affected())
}

/// What one answered sync check decided about the row's link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The answer changed nothing: the link keeps its number and its flags.
    Kept,
    /// The issue closed as completed: clear the link so the next Report files
    /// again, and remember which number closed and when.
    Rearmed,
    /// The issue is gone: clear the link so the next Report files again, and
    /// remember nothing.
    Gone,
    /// The issue was closed as not planned: keep the link and flag the row.
    Declined,
    /// A declined issue was reopened, so filing is live again.
    Reopened,
}

/// Records one sync check in a single statement, guarded on the number it checked.
///
/// The `GET` that produced the decision runs with no statement open, so the row can
/// change under it: a re-link, an unlink or a fresh filing clears or replaces
/// `github_issue_number`. This write therefore applies only while the row still
/// holds the number that was checked, so a link replaced mid-`GET` survives, and the
/// replacement is not stamped as checked on the old number's answer.
///
/// The stamp lands for every answer, whatever it said, which is what keeps a link
/// whose answer stays unusable rotating instead of pinning the front of the queue;
/// a caller leaves a rate-limited or unanswered row unwritten so it is retried first.
/// A [`Check::Rearmed`] answer also stores the close it saw: the cleared number and
/// the instant of this check. [`Check::Gone`] stores nothing.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn record_check(
    db: &impl ConnectionTrait,
    target: EntityKind,
    target_id: i64,
    number: i32,
    check: Check,
    at: DateTime<Utc>,
) -> Result<bool, DbError> {
    // One bind holder for the whole statement: the id, the checked number and
    // the instant, each bound once in that order, and every line that names one
    // of them reads the placeholder `bind` answered instead of a hand-numbered
    // `$n` that a reordering would silently misalign.
    let mut binds = Fragment::new(String::new());
    let id = binds.bind(Value::from(target_id));
    let number = binds.bind(Value::from(number));
    let checked_at = binds.bind(Value::from(at));
    let mut set = vec![format!("github_issue_checked_at = {checked_at}")];
    match check {
        Check::Kept => {}
        Check::Rearmed => set.extend([
            "github_issue_number = NULL".to_owned(),
            "github_issue_filed = NULL".to_owned(),
            "github_issue_closed = FALSE".to_owned(),
            "github_issue_fixed_noted_at = NULL".to_owned(),
            format!("github_issue_last_closed_number = {number}"),
            format!("github_issue_last_closed_at = {checked_at}"),
        ]),
        Check::Gone => set.extend([
            "github_issue_number = NULL".to_owned(),
            "github_issue_filed = NULL".to_owned(),
            "github_issue_closed = FALSE".to_owned(),
            "github_issue_fixed_noted_at = NULL".to_owned(),
        ]),
        Check::Declined => set.push("github_issue_closed = TRUE".to_owned()),
        Check::Reopened => set.push("github_issue_closed = FALSE".to_owned()),
    }
    let sql = format!(
        "UPDATE {} SET {} WHERE id = {id} AND github_issue_number = {number}",
        entity(target).table,
        set.join(", ")
    );
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            binds.values().to_vec(),
        ))
        .await?;
    Ok(result.rows_affected() > 0)
}

/// The rescore's fixed-note reset, as one `SET` item for `alias`'s table.
///
/// The batch carries the decision (`v.reset_note`, from
/// [`flakeradar_core::issue_link::clears_fixed_note`]): a Clean streak of 0
/// clears the stamp and any other streak leaves it alone. The target column is
/// unqualified because a `SET` item names only the column; the alias marks the
/// row the `CASE` reads.
#[must_use]
pub fn fixed_note_reset(alias: &str) -> String {
    format!(
        "github_issue_fixed_noted_at = CASE WHEN v.reset_note THEN NULL \
         ELSE {alias}.github_issue_fixed_noted_at END"
    )
}

/// The filing gate's link condition, as one `WHERE` clause for `alias`'s table.
///
/// The filing gate asks it for `t` and for `j`: a row that already carries a
/// link files nothing, because the number it would file is the one stored here.
/// The alias qualifies the columns because the statement joins the linkable
/// table to its Pipeline or Project.
#[must_use]
pub(crate) fn unlinked(alias: &str) -> String {
    format!("{alias}.github_issue_number IS NULL")
}

/// The fixed-note gate's link condition, as one `WHERE` clause for `alias`'s table.
///
/// The fixed-note gate asks it for `t` and for `j`: only a row that is linked,
/// whose fix has not been noted yet, and whose issue is still open has a note to
/// write. The alias qualifies the columns for the same reason as [`unlinked`].
#[must_use]
pub(crate) fn fix_unnoted(alias: &str) -> String {
    format!(
        "{alias}.github_issue_number IS NOT NULL AND \
         {alias}.github_issue_fixed_noted_at IS NULL AND \
         {alias}.github_issue_closed IS FALSE"
    )
}

/// The largest reopen window `TimeDelta` can represent, in days.
///
/// The window is `now - last_closed <= days`; `chrono` cannot represent a
/// duration wider than `i64::MAX` milliseconds, so a larger setting is clamped
/// rather than panicking. A window this wide keeps every remembered close,
/// which is what a setting that large meant anyway.
const MAX_REOPEN_DAYS: i64 = 100_000;

/// Reads the close a [`Check::Rearmed`] answer stored, for the ids that have one.
///
/// This is the read behind [`reopenable`], the module's answer to which of those
/// closes are still reopenable; an id without a stored close is simply missing
/// from the answer, and an empty `ids` answers empty without a query, because an
/// `IN` list with no id in it is not SQL.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
async fn last_closed(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    ids: &[i32],
) -> Result<BTreeMap<i32, (i32, DateTime<Utc>)>, DbError> {
    let mut map = BTreeMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let sql = format!(
        "SELECT id, github_issue_last_closed_number, github_issue_last_closed_at \
           FROM {} WHERE id IN ({}) AND github_issue_last_closed_number IS NOT NULL",
        entity(kind).table,
        placeholder_list(1, ids.len()),
    );
    let values = ids.iter().map(Value::from).collect();
    for row in rows(db, sql, values).await? {
        let id: i32 = get(&row, "id")?;
        let number: i32 = get(&row, "github_issue_last_closed_number")?;
        let at: DateTime<Utc> = get(&row, "github_issue_last_closed_at")?;
        map.insert(id, (number, at));
    }
    Ok(map)
}

/// The issue numbers a reopen may revive, keyed by the entity id that remembers them.
///
/// A row whose remembered close is at most `reopen_days` before `now` answers its
/// close's number; a close older than the window does not, and neither does a
/// window of 0 or a negative one, which files fresh instead. `reopen_days` is
/// clamped to what `chrono` can represent. A window that asks nothing issues no
/// query, and an empty `ids` is answered by the read without one.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the read of the remembered closes fails.
pub async fn reopenable(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    ids: &[i32],
    reopen_days: i64,
    now: DateTime<Utc>,
) -> Result<BTreeMap<i32, i32>, DbError> {
    if reopen_days <= 0 {
        return Ok(BTreeMap::new());
    }
    let window = TimeDelta::days(reopen_days.clamp(0, MAX_REOPEN_DAYS));
    Ok(last_closed(db, kind, ids)
        .await?
        .into_iter()
        .filter(|(_, (_, at))| now.signed_duration_since(*at) <= window)
        .map(|(id, (number, _))| (id, number))
        .collect())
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
///
/// A named pair, so a caller cannot read the issue number as the streak: the two
/// are both integers, so swapping them in a tuple would compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteRowState {
    /// The Clean streak the row held when the stamp was refused.
    pub clean_streak: i32,
    /// The issue the row is linked to, when it still holds one.
    pub issue_number: Option<i32>,
}

/// Lands the fixed-note stamp only while the row is still noteable.
///
/// The comment POST hands the row over to whoever can change it first: a failure
/// the processor handles mid-POST resets the Clean streak, and a re-armed or
/// replaced link clears the stamp. Stamping unconditionally would undo that
/// reset, so the write is one conditional UPDATE on the state the note was
/// selected for, which PostgreSQL re-checks against the row as of the write.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn stamp_fixed_note(
    db: &impl ConnectionTrait,
    target: EntityKind,
    target_id: i64,
    number: i32,
    threshold: i32,
    at: DateTime<Utc>,
) -> Result<NoteStamp, DbError> {
    let sql = format!(
        "UPDATE {} SET github_issue_fixed_noted_at = $4 WHERE id = $1 \
         AND github_issue_fixed_noted_at IS NULL AND github_issue_number = $2 \
         AND clean_streak >= $3",
        entity(target).table
    );
    let result = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [
                Value::from(target_id),
                Value::from(number),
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
        "SELECT clean_streak, github_issue_number FROM {} WHERE id = $1",
        entity(target).table
    );
    let state = one(db, sql, vec![Value::from(target_id)]).await?;
    let state = match state {
        Some(row) => Some(NoteRowState {
            clean_streak: get(&row, "clean_streak")?,
            issue_number: get(&row, "github_issue_number")?,
        }),
        None => None,
    };
    Ok(NoteStamp {
        stamped: false,
        state,
    })
}
