//! The Issue link a Test or a Job row carries, and the stamps a test stages.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "a fixture fails loudly when the row it reads is not there"
)]

use chrono::{DateTime, FixedOffset};
use flakeradar_core::model::EntityKind;
use flakeradar_core::tracker::TrackerKind;
use flakeradar_db::trackers::{self, NewTracker, TrackerError};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, Value};

use crate::{FIXTURE_INSTANT, TestDb, TestError};

/// The `github_issue_*`-shaped view of one Test or Job's Issue link, for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueLink {
    /// The linked issue number, if the row is a live link.
    pub number: Option<i32>,
    /// The stored issue URL, when the row has a link.
    pub url: Option<String>,
    /// Who filed the issue: FlakeRadar or somebody else.
    pub filed: Option<bool>,
    /// When the issue-state sync last checked the issue, if it has.
    pub checked_at: Option<DateTime<FixedOffset>>,
    /// Whether the issue is declined.
    pub closed: bool,
    /// When a fixed-fix comment was stamped, if it was.
    pub noted_at: Option<DateTime<FixedOffset>>,
    /// The issue number a completed close remembered, if any.
    pub last_closed_number: Option<i32>,
    /// When the sync saw that close, if it remembered one.
    pub last_closed_at: Option<DateTime<FixedOffset>>,
}

impl IssueLink {
    /// Whether the issue-state sync has checked the issue.
    #[must_use]
    pub fn checked(&self) -> bool {
        self.checked_at.is_some()
    }

    /// Whether the fix appears to hold, so the issue was noted once.
    #[must_use]
    pub fn noted(&self) -> bool {
        self.noted_at.is_some()
    }
}

/// The table that holds `kind`'s rows.
#[must_use]
pub fn link_table(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Test => "test_cases",
        EntityKind::Job => "jobs",
    }
}

/// The target column for `kind`.
fn target_column(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::Test => "test_case_id",
        EntityKind::Job => "job_id",
    }
}

/// The default GitHub Tracker's id, inserting it when the test database has none.
///
/// The server never creates a Tracker implicitly; fixtures that exercise filing
/// or links call this explicitly to state the Tracker they assume.
///
/// # Errors
///
/// Returns [`TestError::Database`] when the Tracker cannot be created.
pub async fn ensure_test_default_tracker(db: &impl ConnectionTrait) -> Result<i32, TestError> {
    if let Some(tracker) = trackers::list_trackers(db)
        .await?
        .into_iter()
        .find(|tracker| tracker.is_default)
    {
        return Ok(tracker.id);
    }
    let id = trackers::reserve_tracker_id(db).await?;
    let new = NewTracker {
        name: "GitHub".to_owned(),
        kind: TrackerKind::GitHub,
        address: "https://github.com".to_owned(),
        issue_label: "flakeradar".to_owned(),
        declined_label: "wontfix".to_owned(),
        default_destination: None,
        enabled: true,
        is_default: true,
        credential: None,
    };
    trackers::insert_tracker(db, id, &new, FIXTURE_INSTANT)
        .await
        .map(|tracker| tracker.id)
        .map_err(|error| match error {
            TrackerError::Database(db_error) => TestError::Flakeradar(db_error),
            other => TestError::Fixture(other.to_string()),
        })
}

/// Reads one Test's or Job's Issue link.
pub async fn link_of(db: &TestDb, kind: EntityKind, id: i32) -> IssueLink {
    let column = target_column(kind);
    let sql = format!(
        "SELECT key, url, filed, checked_at, state, fixed_noted_at, closed_at FROM issue_links \
         WHERE {column} = $1"
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [Value::from(id)],
        ))
        .await
        .expect("the row reads");
    let Some(row) = row else {
        return IssueLink {
            number: None,
            url: None,
            filed: None,
            checked_at: None,
            closed: false,
            noted_at: None,
            last_closed_number: None,
            last_closed_at: None,
        };
    };
    let key: String = row.try_get("", "key").expect("a key");
    let url: String = row.try_get("", "url").expect("a url");
    let state: String = row.try_get("", "state").expect("a state");
    let checked_at: Option<DateTime<FixedOffset>> = row.try_get("", "checked_at").expect("stamp");
    let noted_at: Option<DateTime<FixedOffset>> = row.try_get("", "fixed_noted_at").expect("stamp");
    let closed_at: Option<DateTime<FixedOffset>> = row.try_get("", "closed_at").expect("stamp");
    if state == "closed" {
        return IssueLink {
            number: None,
            url: Some(url),
            filed: None,
            checked_at: checked_at.map(|at| at.fixed_offset()),
            closed: false,
            noted_at: noted_at.map(|at| at.fixed_offset()),
            last_closed_number: key.parse::<i32>().ok(),
            last_closed_at: closed_at.map(|at| at.fixed_offset()),
        };
    }
    IssueLink {
        number: key.parse::<i32>().ok(),
        url: Some(url),
        filed: row.try_get("", "filed").expect("filed"),
        checked_at: checked_at.map(|at| at.fixed_offset()),
        closed: state == "declined",
        noted_at: noted_at.map(|at| at.fixed_offset()),
        last_closed_number: None,
        last_closed_at: None,
    }
}

/// The link a test stages, built one column at a time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stamp {
    number: Option<i32>,
    filed: Option<bool>,
    checked: bool,
    closed: bool,
    last_closed: Option<(i32, DateTime<FixedOffset>)>,
}

/// A stamp with no link and no check.
#[must_use]
pub fn stamp() -> Stamp {
    Stamp::default()
}

impl Stamp {
    /// Links issue `number`, filed by FlakeRadar.
    #[must_use]
    pub fn number(mut self, number: i32) -> Self {
        self.number = Some(number);
        self.filed = Some(true);
        self
    }

    /// Links issue `number`, filed by somebody else.
    #[must_use]
    pub fn number_filed_elsewhere(mut self, number: i32) -> Self {
        self.number = Some(number);
        self.filed = Some(false);
        self
    }

    /// Records that the issue-state sync has checked the issue.
    #[must_use]
    pub fn checked(mut self) -> Self {
        self.checked = true;
        self
    }

    /// Records that GitHub closed the issue as not planned.
    #[must_use]
    pub fn closed(mut self) -> Self {
        self.closed = true;
        self
    }

    /// Stores the close the sync remembered: the cleared issue `number`, seen at `at`.
    #[must_use]
    pub fn last_closed(mut self, number: i32, at: DateTime<FixedOffset>) -> Self {
        self.last_closed = Some((number, at));
        self
    }
}

/// The Repo name one entity belongs to.
async fn repo_of(db: &impl ConnectionTrait, kind: EntityKind, id: i32) -> Result<String, DbErr> {
    let sql = match kind {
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
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [Value::from(id)],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the linked row".to_owned()))?;
    row.try_get("", "repo_name")
}

/// Stages one link row from a builder, creating the default Tracker when needed.
pub(crate) async fn stage_builder_link(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    id: i32,
    number: i32,
    noted_at: Option<DateTime<FixedOffset>>,
) -> Result<(), TestError> {
    let repo = repo_of(db, kind, id).await?;
    let tracker_id = ensure_test_default_tracker(db).await?;
    let destination = repo.clone();
    let url = format!("https://github.com/{destination}/issues/{number}");
    let column = target_column(kind);
    let sql = format!(
        "INSERT INTO issue_links ({column}, tracker_id, destination, issue_id, key, url, state, \
         filed, checked_at, fixed_noted_at) VALUES ($1, $2, $3, $4, $5, $6, 'open', false, NULL, $7) \
         ON CONFLICT ({column}) WHERE {column} IS NOT NULL DO UPDATE SET \
         tracker_id = EXCLUDED.tracker_id, destination = EXCLUDED.destination, \
         issue_id = EXCLUDED.issue_id, key = EXCLUDED.key, url = EXCLUDED.url, state = 'open', \
         filed = false, fixed_noted_at = EXCLUDED.fixed_noted_at, closed_at = NULL"
    );
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [
            Value::from(id),
            Value::from(tracker_id),
            Value::from(destination),
            Value::from(number.to_string()),
            Value::from(number.to_string()),
            Value::from(url),
            Value::from(noted_at),
        ],
    ))
    .await?;
    Ok(())
}

/// Writes `stamp` over one Test's or Job's Issue link row, as an earlier pass would have.
pub async fn stamp_link(db: &TestDb, kind: EntityKind, id: i32, stamp: Stamp) {
    let repo = repo_of(db.connection(), kind, id)
        .await
        .expect("the entity row reads");
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let column = target_column(kind);
    if let Some(number) = stamp.number {
        let destination = repo.clone();
        let url = format!("https://github.com/{destination}/issues/{number}");
        let state = if stamp.closed { "declined" } else { "open" };
        // Fixture timestamps come from the fixed test clock, never the wall clock.
        let checked_at = stamp.checked.then_some(FIXTURE_INSTANT.fixed_offset());
        let sql = format!(
            "INSERT INTO issue_links ({column}, tracker_id, destination, issue_id, key, url, state, \
             filed, checked_at, closed_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NULL) \
             ON CONFLICT ({column}) WHERE {column} IS NOT NULL DO UPDATE SET \
             tracker_id = EXCLUDED.tracker_id, destination = EXCLUDED.destination, \
             issue_id = EXCLUDED.issue_id, key = EXCLUDED.key, url = EXCLUDED.url, \
             state = EXCLUDED.state, filed = EXCLUDED.filed, checked_at = EXCLUDED.checked_at, \
             closed_at = NULL"
        );
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    Value::from(id),
                    Value::from(tracker_id),
                    Value::from(destination),
                    Value::from(number.to_string()),
                    Value::from(number.to_string()),
                    Value::from(url),
                    Value::from(state),
                    Value::from(stamp.filed.unwrap_or(false)),
                    Value::from(checked_at),
                ],
            ))
            .await
            .expect("the stamp writes");
        return;
    }
    if let Some((number, at)) = stamp.last_closed {
        let destination = repo.clone();
        let url = format!("https://github.com/{destination}/issues/{number}");
        let sql = format!(
            "INSERT INTO issue_links ({column}, tracker_id, destination, issue_id, key, url, state, \
             filed, checked_at, closed_at) VALUES ($1, $2, $3, $4, $5, $6, 'closed', false, $7, $8) \
             ON CONFLICT ({column}) WHERE {column} IS NOT NULL DO UPDATE SET \
             tracker_id = EXCLUDED.tracker_id, destination = EXCLUDED.destination, \
             issue_id = EXCLUDED.issue_id, key = EXCLUDED.key, url = EXCLUDED.url, \
             state = 'closed', filed = false, checked_at = EXCLUDED.checked_at, \
             closed_at = EXCLUDED.closed_at"
        );
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [
                    Value::from(id),
                    Value::from(tracker_id),
                    Value::from(destination),
                    Value::from(number.to_string()),
                    Value::from(number.to_string()),
                    Value::from(url),
                    Value::from(stamp.checked.then_some(FIXTURE_INSTANT.fixed_offset())),
                    Value::from(at),
                ],
            ))
            .await
            .expect("the remembered close writes");
        return;
    }
    let sql = format!("DELETE FROM issue_links WHERE {column} = $1");
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [Value::from(id)],
        ))
        .await
        .expect("the link clears");
}

/// Clears one Test's or Job's fixed-note stamp, as a failing Run would.
pub async fn clear_note(db: &TestDb, kind: EntityKind, id: i32) {
    let column = target_column(kind);
    let sql = format!("UPDATE issue_links SET fixed_noted_at = NULL WHERE {column} = $1");
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [Value::from(id)],
        ))
        .await
        .expect("the stamp clears");
}

/// Stamps one Test's or Job's fixed-note column, as a posted comment would.
pub async fn stamp_note(db: &TestDb, kind: EntityKind, id: i32) {
    let column = target_column(kind);
    let sql = format!("UPDATE issue_links SET fixed_noted_at = now() WHERE {column} = $1");
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [Value::from(id)],
        ))
        .await
        .expect("the fixed-note stamp writes");
}
