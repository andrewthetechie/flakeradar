//! The read services the REST routes and the MCP server share.
//!
//! Every function takes the connection and returns a DTO from `flakeradar-core`,
//! so both front doors expose exactly the same data. The statements keep the
//! shapes the spike proved, including the `LATERAL ... LIMIT` lookups the
//! leaderboard filters with, so a plan that reads them one row at a time stays.
//!
//! The leaderboard is one engine with a descriptor per entity: the threshold
//! rule, the stable-hiding default, search, the issue filter and the new-flaky
//! window are stated once, and only an intended per-entity difference is
//! descriptor data. Both boards answer the one listing entry point with a
//! [`Listing`] of their own [`EntityFilters`], whose paging and sorting the engine
//! defaults, and each filter states its condition once too, as a method of its
//! own that takes the entity.

// Rust guideline compliant 2026-07-21

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use flakeradar_core::{
    classify::FailureCategory, defaults, dto::CiRunFailedJobOut, dto::CiRunFailuresOut,
    dto::CiRunTestFailureOut, dto::ExecutionOut, dto::ExplainingTestOut, dto::HistoryOut,
    dto::JobExecutionOut, dto::JobHistoryOut, dto::JobOut, dto::JobPage, dto::JobSummaryOut,
    dto::LocationOut, dto::RepoOut, dto::ReportCountsOut, dto::RunnerStatOut, dto::ScorePointOut,
    dto::SummaryOut, dto::TestJobLinkOut, dto::TestOut, dto::TestPage, helpers::LocationRef,
    helpers::escape_like, helpers::job_issue_url, helpers::permalink, helpers::repo_path,
    helpers::tier_for, helpers::trend_for, identity::IdentityError, identity::normalize_project,
    identity::normalize_repo, model::EntityKind, model::ExecutionStatus, model::FailedJobOutcome,
    model::JobOutcome, model::JobStatus, model::ReportStatus, model::Trend, types::CiRunAttempt,
    types::CiRunId,
};
use sea_orm::{ConnectionTrait, QueryResult, Value};
use serde::Serialize;
use serde_json::Value as JsonValue;

use crate::attribution::{
    explained_ci_job_ids, int_array, job_execution_explained_sql, job_window_ids_overall_sql,
    summary_explaining_siblings,
};
use crate::clock::SharedClock;
use crate::decision::DecisionKind;
use crate::entity::{
    Entity, IMPACT_COLUMNS, entity, impact_lateral_sql, impact_since, job_out, row_prefix,
    stored_category, test_flags, test_out,
};
use crate::error::DbError;
use crate::score_history;
use crate::sql::{
    Binds, Fragment, ci_run_id, execution_status, get, id, one, optional_timestamp,
    placeholder_list, required_one, rows, score, timestamp,
};
use crate::tier;

/// The dashboard tiles' "became flaky recently" window, in days.
///
/// The tiles answer "what needs attention this week", so a day short of one week
/// is the window a reviewer of a CI dashboard reads. The same number is the
/// default `new_within_days` filter: changing it changes every served tile without
/// an error.
pub const NEW_FLAKY_DAYS: i64 = 7;

/// The Score-history window the dashboard tiles sum over, in days.
///
/// A tile shows a month of movement, which is the span a person compares against
/// "last month". The window also decides how much Score history a summary read
/// scans, so widening it costs a longer range scan of `test_score_history`;
/// narrowing it hides a Test that went flaky before a weekend's confusion.
pub const SUMMARY_WINDOW_DAYS: i64 = 30;

/// The window the impact fields count failures in, in days.
///
/// A month is the span a reviewer ranks flakes over — the same horizon as
/// [`SUMMARY_WINDOW_DAYS`] — and it is what the issue's cost ranking asks for.
/// The window is computed on read, so widening it lengthens the Executions scan
/// the lateral does for every row of a page, and narrowing it drops the failures
/// an older bad week cost.
pub const IMPACT_DAYS: i64 = 30;

/// How many runner groups `get_job` returns, worst unexplained rate first.
///
/// One Job's executions are grouped by runner, and a matrix with more than ten
/// distinct runners is rare; the detail view shows a table, so the tail is cut
/// rather than paginated. Raising it makes the detail response larger, and a
/// Job with hundreds of ephemeral runner names would answer a table nobody
/// reads; lowering it hides the runner that is failing.
pub const RUNNER_STATS_LIMIT: usize = 10;

/// How many failing Tests one failed Job execution lists as explanation.
///
/// The list answers "which Tests failed in this Job attempt", and one attempt
/// rarely fails more than a handful. It is bounded because a suite with a broken
/// fixture can fail every Test it has, and the answer embeds each one's message:
/// 20 keeps one such attempt from filling a response that a matrix of failing
/// Jobs then multiplies.
pub const EXPLAINED_TESTS_MAX: usize = 20;

/// The most failures one CI run attempt lists.
///
/// `actions/summary/summary.sh` and Fabro read this answer, and a CI run that
/// fails a whole matrix fails hundreds of Tests at once. 500 covers the runs
/// these consumers see; the answer carries a `truncated` flag, so a larger run is
/// cut and says so rather than answering a body of unbounded size. Raising it
/// grows every summary answer that hits the cap; lowering it truncates a real
/// matrix failure.
pub const FAILURES_LIMIT: i64 = 500;

/// The most characters of a failure message a CI run listing keeps.
///
/// The listing is a table of failures, not a report of them: one line of context
/// per Test, so the first 1024 code points hold an assertion error and the start
/// of its traceback. The full text stays in the Run's Executions, which the
/// history route serves. Raising it makes every truncated failure cost more, and
/// a matrix failure multiplies that by [`FAILURES_LIMIT`].
pub const CI_RUN_MESSAGE_MAX: usize = 1024;

/// How many history rows a detail response embeds by default.
///
/// The detail view plots a Test's recent Executions and the frontend reads this
/// default when it sends no `limit`. 60 is enough points to see a flake pattern
/// on a chart; the route accepts up to [`MAX_EXECUTIONS_LIMIT`] for a caller that
/// wants a longer run.
pub const DEFAULT_EXECUTIONS_LIMIT: i64 = 60;

/// The largest `limit` a detail response accepts.
///
/// A request above it is refused with a 422 rather than answered with a body of
/// unbounded size, because every row carries a message and details.
/// 500 is a full page of a well-tested suite's history; raising it multiplies
/// the largest response the database has to build, and lowering it refuses a
/// request the frontend can make.
pub const MAX_EXECUTIONS_LIMIT: i64 = 500;

/// The page a listing answers when its options name none.
///
/// Pages count from 1, so a caller that names no paging is shown the top of the
/// board rather than an empty one. The route validates a named page against the
/// same lower bound, so this constant only ever answers a caller that builds its
/// own options, such as an MCP tool.
const DEFAULT_PAGE: i64 = 1;

/// The values a read needs that the configuration owns.
#[derive(Clone)]
pub struct ReadSettings {
    /// The Flakiness score at or above which a Test or Job counts as flaky.
    pub flake_threshold: f64,
    /// Consecutive failures at which a Test counts as broken; `0` disables it.
    pub broken_streak: i64,
    /// How many recent Executions the runner statistics weigh.
    pub score_window: usize,
    /// How many days after a Test is first seen it still counts as new; only
    /// the `new` read uses it, so changing it changes nothing already stored.
    pub new_test_days: i64,
    /// Where "today" comes from, so a test controls the history cut-offs.
    pub clock: SharedClock,
}

impl std::fmt::Debug for ReadSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadSettings")
            .field("flake_threshold", &self.flake_threshold)
            .field("broken_streak", &self.broken_streak)
            .field("score_window", &self.score_window)
            .finish_non_exhaustive()
    }
}

impl Default for ReadSettings {
    fn default() -> Self {
        Self {
            flake_threshold: defaults::FLAKE_THRESHOLD,
            broken_streak: defaults::BROKEN_STREAK,
            score_window: defaults::SCORE_WINDOW,
            new_test_days: defaults::NEW_TEST_DAYS,
            clock: std::sync::Arc::new(crate::clock::SystemClock),
        }
    }
}

impl ReadSettings {
    /// The UTC day the history reads are relative to.
    fn today(&self) -> NaiveDate {
        self.clock.today()
    }
}

/// Which Tests a query covers.
///
/// A name is normalized on construction, so a `Scope` only ever holds the
/// spellings the identity rules accept and an un-normalized scope cannot exist.
/// `project` requires `repo`, because the same Project name exists in other
/// Repos; a caller that gives only a Project is refused before any query runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    repo: Option<String>,
    project: Option<String>,
}

impl Scope {
    /// A scope for a normalized Repo and optionally a normalized Project.
    ///
    /// An absent name stays absent, which means "no narrowing": only a name that
    /// is given is normalized, so no `default` Project is invented for `None`.
    ///
    /// # Errors
    ///
    /// Returns [`ScopeError::RepoName`] or [`ScopeError::ProjectName`] when a
    /// given name breaks its identity rule, checking the Repo first, and then
    /// [`ScopeError::ProjectWithoutRepo`] when a Project is given without a
    /// Repo. That order is the one the REST and MCP filters refuse in today.
    pub fn new(repo: Option<String>, project: Option<String>) -> Result<Self, ScopeError> {
        let repo = match repo {
            Some(raw) => Some(normalize_repo(&raw).map_err(ScopeError::RepoName)?),
            None => None,
        };
        let project = match project {
            Some(raw) => Some(normalize_project(Some(&raw)).map_err(ScopeError::ProjectName)?),
            None => None,
        };
        if project.is_some() && repo.is_none() {
            return Err(ScopeError::ProjectWithoutRepo);
        }
        Ok(Self { repo, project })
    }

    /// A scope that names a Repo and never a Project, which is the shape every
    /// Job read takes: a Job belongs to its Repo through its Pipeline.
    ///
    /// # Errors
    ///
    /// Returns [`ScopeError::RepoName`] when the given Repo name breaks its
    /// identity rule; with no Project named there is nothing else to refuse.
    pub fn for_repo(repo: Option<String>) -> Result<Self, ScopeError> {
        Self::new(repo, None)
    }

    /// The Repo's `owner/name`, when the scope names one.
    #[must_use]
    pub fn repo(&self) -> Option<&str> {
        self.repo.as_deref()
    }

    /// The Project's name, which a scope only holds beside a Repo.
    #[must_use]
    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }
}

/// Why a [`Scope`] cannot be built.
///
/// The two identity variants render the rules' own sentences, with the value as
/// it was given, because that is what both front doors publish for a bad name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScopeError {
    /// The Repo name is not a lowercase `owner/name`.
    #[error(transparent)]
    RepoName(IdentityError),
    /// The Project name is not 1–100 lowercase characters.
    #[error(transparent)]
    ProjectName(IdentityError),
    /// A Project name is unique only within its Repo, so a Project needs one.
    #[error("project filter requires repo")]
    ProjectWithoutRepo,
}

/// The sort orders both leaderboards share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    /// Worst score first.
    #[default]
    Score,
    /// Most recent first.
    LastSeen,
    /// Most Proven flakes first.
    Proven,
    /// Most impacted CI runs first.
    Impact,
}

impl SortKey {
    /// The spellings the query parameter takes, in the order the 422 lists them.
    pub const SPELLINGS: [&'static str; 4] = ["score", "last_seen", "proven", "impact"];

    /// Parses the query parameter's value.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "score" => Some(Self::Score),
            "last_seen" => Some(Self::LastSeen),
            "proven" => Some(Self::Proven),
            "impact" => Some(Self::Impact),
            _ => None,
        }
    }
}

/// The Score ordering the leaderboard page and both search reads share, so a
/// search answers the same question in the same order the board does. The
/// names are bare: every caller selects the entity's own row, so each names
/// one output column.
fn score_order() -> &'static str {
    "flakiness_score DESC, last_seen_at DESC, id"
}

/// The errors a read can answer with.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The statement failed.
    #[error(transparent)]
    Database(#[from] DbError),
    /// The Repo, CI run or attempt is unknown; the text is the 404 detail.
    #[error("{0}")]
    NotFound(String),
}

/// Adds the Scope's conditions against the given Repo and Project aliases.
fn scope_conditions(scope: &Scope, repo_column: &str, project_column: &str, filter: &mut Binds) {
    if let Some(repo) = scope.repo() {
        filter.eq(repo_column, Value::from(repo.to_owned()));
    }
    if let Some(project) = scope.project() {
        filter.eq(project_column, Value::from(project.to_owned()));
    }
}

/// Adds the Scope's conditions for one entity, naming the columns its descriptor
/// holds: the Repo always, and the Project only when the entity's statements have
/// a Project column to bind. A Jobs statement names none, because its `p` is the
/// pipelines table.
pub(crate) fn apply_scope(scope: &Scope, descriptor: &Entity, filter: &mut Binds) {
    if let Some(repo) = scope.repo() {
        filter.eq(descriptor.scope_repo, Value::from(repo.to_owned()));
    }
    if let (Some(project), Some(project_column)) = (scope.project(), descriptor.scope_project) {
        filter.eq(project_column, Value::from(project.to_owned()));
    }
}

/// The join a view of "became flaky recently" adds: the per-row newest old
/// history point, with the cut-off day as its bind.
///
/// Shared by the `new_within_days` filter, the new-flaky tile and the digest's
/// recovered list, so none of them builds the lateral text itself.
pub(crate) fn newest_history_join(kind: EntityKind, alias: &str, cutoff: NaiveDate) -> Fragment {
    let (lateral, values) = score_history::newest_history_before(kind, alias, cutoff).into_parts();
    let mut fragment = Fragment::new(format!(" LEFT JOIN LATERAL ({lateral}) AS past ON true"));
    for value in values {
        fragment.bind(value);
    }
    fragment
}

/// A leaderboard filter the caller selected, with the value it was selected with.
///
/// The variants cover both entities: the arm of [`EntityFilters`] decides which of
/// them a listing can reach, so a Job listing never carries a Tests-only filter.
/// Each variant states its own condition once, for whichever entity it is asked
/// about, and its own effect on the tiers a listing returns.
enum Filter<'a> {
    /// A literal substring of the Test's file.
    File(&'a str),
    /// The Failure category to list.
    Category(FailureCategory),
    /// The quarantine state to list.
    Quarantined(bool),
    /// The acknowledgement state to list.
    Acknowledged(bool),
    /// Only broken Tests.
    Broken,
    /// Only Tests first seen within the new-test window.
    New,
    /// The exact Pipeline name to list.
    Pipeline(&'a str),
    /// The search text, matched against the entity's own columns.
    Search(&'a str),
    /// Whether the entity has a linked issue.
    HasIssue(bool),
    /// The window, in days, of the "became flaky recently" filter.
    NewWithinDays(i64),
}

impl Filter<'_> {
    /// Adds this filter's condition to `filter`, binding its value, for `entity`.
    ///
    /// A filter is stated once here rather than once per entity: the condition takes
    /// the entity the way `Entity`'s `search` takes the search text, so
    /// the Tests and Jobs boards read the same rule and differ only in
    /// the column prefix. `Board::run` appends the conditions a listing built before
    /// its own, so a filter's binds come first in both statements it runs.
    fn condition(&self, entity: &'static Entity, filter: &mut Binds, settings: &ReadSettings) {
        let alias = entity.alias;
        match self {
            // A literal substring, matched case-insensitively.
            Self::File(file) => {
                let placeholder = filter.bind(Value::from(format!("%{}%", escape_like(file))));
                filter.raw(format!("{alias}.file ILIKE {placeholder} ESCAPE '\\'"));
            }
            Self::Category(category) => filter.eq(
                &format!("{alias}.failure_category"),
                Value::from(category.as_str().to_owned()),
            ),
            Self::Quarantined(quarantined) => {
                // The column is the one the decision's stated mechanism says a read
                // asks: the stored boolean, never the expiry it leaves behind.
                let flag = DecisionKind::Quarantine.expiry().read_column();
                filter.eq(&format!("{alias}.{flag}"), Value::from(*quarantined));
            }
            // The comparison is the one the decision's stated mechanism names.
            Self::Acknowledged(acknowledged) => {
                let now = settings.clock.now();
                filter.condition(if *acknowledged {
                    DecisionKind::Acknowledge.live_condition(alias, now)
                } else {
                    DecisionKind::Acknowledge.lapsed_condition(alias, now)
                });
            }
            // Detection disabled (`broken_streak == 0`): `is_broken` is false for every
            // row, so nothing is broken. The comparison and its bound live in `tier`.
            Self::Broken => filter.condition(tier::broken(
                alias,
                (settings.broken_streak > 0).then_some(settings.broken_streak),
            )),
            // The window is the one `is_new` applies per row.
            Self::New => {
                let placeholder = filter.bind(Value::from(
                    settings.clock.now().with_timezone(&Utc)
                        - Duration::days(settings.new_test_days),
                ));
                filter.raw(format!("{alias}.first_seen_at > {placeholder}"));
            }
            // The Pipeline is named by the board's own `FROM` join rather than by the
            // entity's alias, so the alias only keeps this arm's shape uniform.
            Self::Pipeline(pipeline) => {
                filter.eq("p.name", Value::from(pipeline.to_owned()));
            }
            Self::Search(text) => filter.condition((entity.search)(text)),
            Self::HasIssue(wanted) => {
                filter.raw(if *wanted {
                    format!("{} IS NOT NULL", entity.issue_column)
                } else {
                    format!("{} IS NULL", entity.issue_column)
                });
            }
            // The window compares a past Score, which has no `flaky_since`:
            // history records the score of its own day, not today's tier state.
            Self::NewWithinDays(_) => {
                let placeholder = filter.bind(Value::from(settings.flake_threshold));
                filter.raw(format!(
                    "(past.score IS NULL OR past.score < {placeholder})"
                ));
            }
        }
    }

    /// Whether selecting this filter keeps the stable rows it selected.
    ///
    /// A quarantined Test is listed while its flag is set, an acknowledged row while
    /// its acknowledgement is live, and a broken or new Test whatever it scores:
    /// whoever asked for those wants to see the ones that score zero. The filters
    /// this method does not name narrow by name, by kind or by the row's own Issue
    /// link or history, so none of them asks for a stable row to be shown.
    /// ADR 0004: Jobs have no Quarantine, so the arm a Job listing carries reaches
    /// only the acknowledged case.
    fn keeps_stable_rows(&self) -> bool {
        matches!(
            self,
            Self::Quarantined(true) | Self::Acknowledged(true) | Self::Broken | Self::New
        )
    }

    /// Whether selecting this filter leaves the listing only flaky rows.
    ///
    /// The "became flaky recently" window compares a past Score, so a stable row
    /// that went flaky inside the window is the answer a caller wants; every other
    /// filter either keeps the stable rows it selected or hides none.
    fn forces_flaky_only(&self) -> bool {
        matches!(self, Self::NewWithinDays(_))
    }

    /// The join this filter's condition needs, appended to `filter` with its binds,
    /// for `entity`; `None` when the filter needs none.
    ///
    /// The window is the one filter whose condition names a column no other part of
    /// the statement joins, so it states its own lateral rather than having the
    /// board write it. `Board::run` appends the answer before the condition.
    fn join(
        &self,
        entity: &'static Entity,
        today: NaiveDate,
        filter: &mut Binds,
    ) -> Option<String> {
        match self {
            Self::NewWithinDays(days) => Some(filter.embed(newest_history_join(
                entity.kind,
                entity.alias,
                today - Duration::days(*days),
            ))),
            _ => None,
        }
    }
}

/// Which tiers a leaderboard listing may return.
///
/// The three cases are the engine's whole tier rule, decided once by
/// [`TierFilter::of`], so `flaky_only` and `include_stable` cannot be combined
/// into a state the query has to guess about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TierFilter {
    /// The rows whose stored flaky state is set: the MCP flaky-only listing
    /// and the "became flaky recently" window.
    FlakyOnly,
    /// Above a zero score, or flaky: the stable-hiding default.
    AboveZero,
    /// Every row.
    All,
}

impl TierFilter {
    /// The tier a listing returns, from the options' two flags and the entity's
    /// selected filters.
    ///
    /// Each selected filter contributes its own `keeps_stable_rows`, so the tier
    /// rule asks the filter instead of reading a flag the caller derives from its
    /// own filter struct.
    fn of(options: &ListOptions, filters: &EntityFilters) -> Self {
        let selected = filters.selected();
        let searching = selected
            .iter()
            .any(|filter| matches!(filter, Filter::Search(_)));
        let keeps_stable_rows = selected.iter().any(Filter::keeps_stable_rows);
        if options.flaky_only || selected.iter().any(Filter::forces_flaky_only) {
            Self::FlakyOnly
        } else if !options.include_stable && !searching && !keeps_stable_rows {
            Self::AboveZero
        } else {
            Self::All
        }
    }
}

/// One leaderboard request: the entity, the caller's options and the extra filters.
struct Board<'a> {
    /// The entity being listed.
    entity: &'static Entity,
    /// The sort and paging options.
    options: &'a ListOptions,
    /// The conditions the wrapper scoped and filtered with.
    filter: Binds,
    /// The listing's filters, whose selected ones state their own join and condition.
    filters: &'a EntityFilters,
    /// The read settings, whose Flake threshold the window's condition compares.
    settings: &'a ReadSettings,
    /// The tier the listing returns, decided by the caller.
    tier: TierFilter,
    /// The UTC day the history cut-offs are relative to.
    today: NaiveDate,
    /// The instant the impact window starts, from the settings' clock.
    impact_since: DateTime<Utc>,
}

/// What one page of the engine returned.
struct BoardPage {
    rows: Vec<QueryResult>,
    total: i64,
    /// The page the engine answered, after its default.
    page: i64,
    /// The page size the engine answered, after its default.
    page_size: i64,
}

impl Board<'_> {
    /// Runs the count and the page over the filters, in the one place the shared
    /// rules are stated.
    async fn run(self, db: &impl ConnectionTrait) -> Result<BoardPage, DbError> {
        let mut conditions = self.filter;

        let mut joins = String::new();
        match self.tier {
            TierFilter::FlakyOnly => {
                conditions.raw(tier::flaky_only(self.entity.alias));
            }
            TierFilter::AboveZero => {
                // A row can be flaky at a score of 0 when the Recover threshold
                // is 0, so the state counts as above zero on its own.
                conditions.raw(tier::not_stable(self.entity.alias));
            }
            TierFilter::All => {}
        }

        for selected in self.filters.selected() {
            if let Some(join) = selected.join(self.entity, self.today, &mut conditions) {
                joins.push_str(&join);
            }
            selected.condition(self.entity, &mut conditions, self.settings);
        }

        joins.push_str(&conditions.embed(impact_lateral_sql(self.entity.kind, self.impact_since)));

        let base = format!(
            "{}{} {}{}{}",
            self.entity.select,
            IMPACT_COLUMNS,
            self.entity.from,
            joins,
            conditions.suffix()
        );
        let count_sql = format!("SELECT count(*) AS total FROM ({base}) AS matches");
        let count = one(db, count_sql, conditions.values().to_vec()).await?;
        let total: i64 = match count {
            Some(row) => get(&row, "total")?,
            None => 0,
        };

        let sort = self.options.sort.unwrap_or(SortKey::Score);
        let page = self.options.page.unwrap_or(DEFAULT_PAGE);
        let page_size = self
            .options
            .page_size
            .unwrap_or(defaults::DEFAULT_PAGE_SIZE);
        let order = match sort {
            SortKey::Score => score_order(),
            SortKey::LastSeen => "last_seen_at DESC, id DESC",
            SortKey::Proven => "confirmed_flake_count DESC, flakiness_score DESC, id",
            // The lateral's own output column, so the page orders it bare.
            SortKey::Impact => "impacted_runs DESC, flakiness_score DESC, id",
        };
        let limit = conditions.bind(Value::from(page_size));
        // A page whose offset does not fit is an error rather than a wrapped
        // offset: the route refuses such a page, and a caller building the
        // options itself is told instead of being answered another page's rows.
        let offset_rows = page
            .saturating_sub(1)
            .checked_mul(page_size)
            .ok_or(DbError::PageOffsetTooLarge { page, page_size })?;
        let offset = conditions.bind(Value::from(offset_rows));
        let values = conditions.into_values();
        let page_sql = format!("{base} ORDER BY {order} LIMIT {limit} OFFSET {offset}");
        let rows = rows(db, page_sql, values).await?;
        Ok(BoardPage {
            rows,
            total,
            page,
            page_size,
        })
    }
}

/// Every Repo with its Projects, ordered by Repo name then Project name.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn list_repos(db: &impl ConnectionTrait) -> Result<Vec<RepoOut>, DbError> {
    let sql = "SELECT r.name AS repo, p.name AS project, p.root AS root \
                 FROM projects p JOIN repos r ON r.id = p.repo_id \
                ORDER BY r.name, p.name";
    let mut repos: Vec<RepoOut> = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        let repo: String = get(&row, "repo")?;
        let project = flakeradar_core::dto::ProjectOut {
            name: get(&row, "project")?,
            root: get(&row, "root")?,
        };
        match repos.last_mut() {
            Some(last) if last.name == repo => last.projects.push(project),
            _ => repos.push(RepoOut {
                name: repo,
                projects: vec![project],
            }),
        }
    }
    Ok(repos)
}

impl ListOptions {
    /// The MCP "top flaky" listing: one page, and flaky-only unless the caller
    /// asked for suspect rows too. `sort` is `None` for the engine's default order.
    #[must_use]
    pub fn top_flaky(page_size: i64, include_suspect: bool, sort: Option<SortKey>) -> Self {
        Self {
            include_stable: false,
            flaky_only: !include_suspect,
            sort,
            page: Some(1),
            page_size: Some(page_size),
        }
    }
}

/// The Tests-only listing filters the engine must not know about.
#[derive(Debug, Clone, Default)]
pub struct TestListFilters {
    /// A literal substring of the Test's file.
    pub file: Option<String>,
    /// The Failure category to list.
    pub category: Option<FailureCategory>,
    /// The quarantine state to list; `None` lists both.
    pub quarantined: Option<bool>,
    /// The acknowledgement state to list; `None` lists both.
    pub acknowledged: Option<bool>,
    /// Whether to list only broken Tests.
    pub broken: bool,
    /// Whether to list only Tests first seen within the new-test window of
    /// `new_test_days` days.
    pub new: bool,
    /// The search text; an empty string behaves as none.
    pub q: Option<String>,
    /// Whether the entity has a linked issue; `None` lists both.
    pub has_issue: Option<bool>,
    /// The window, in days, of the "became flaky recently" filter.
    pub new_within_days: Option<i64>,
}

/// The Jobs-only listing filters the engine must not know about.
#[derive(Debug, Clone, Default)]
pub struct JobListFilters {
    /// The exact Pipeline name to list.
    pub pipeline: Option<String>,
    /// The acknowledgement state to list; `None` lists both.
    pub acknowledged: Option<bool>,
    /// The search text; an empty string behaves as none.
    pub q: Option<String>,
    /// Whether the entity has a linked issue; `None` lists both.
    pub has_issue: Option<bool>,
    /// The window, in days, of the "became flaky recently" filter.
    pub new_within_days: Option<i64>,
}

/// The paging and sorting a leaderboard request asks for.
///
/// The three optional fields hold what the caller named; `None` leaves the choice
/// to the engine, which applies each default once in `Board::run`.
#[derive(Debug, Clone, Default)]
pub struct ListOptions {
    /// Whether to include rows with a zero score.
    pub include_stable: bool,
    /// Whether only flaky rows may be returned.
    pub flaky_only: bool,
    /// The sort order; `None` asks for the engine's default order.
    pub sort: Option<SortKey>,
    /// The page number, from 1; `None` asks for the engine's first page.
    pub page: Option<i64>,
    /// How many rows a page holds; `None` asks for the engine's default page.
    pub page_size: Option<i64>,
}

/// The listing filters of one entity, in that entity's own shape.
///
/// The two arms are the whole difference between the leaderboards' filters: a Job
/// listing cannot carry `quarantined`, `broken` or `new`, and a Test listing cannot
/// carry `pipeline`, because the arm's struct does not hold them.
#[derive(Debug, Clone)]
pub enum EntityFilters {
    /// The Tests leaderboard's filters.
    Test(TestListFilters),
    /// The Jobs leaderboard's filters.
    Job(JobListFilters),
}

impl EntityFilters {
    /// The entity these filters are for: the arm they were built from.
    fn kind(&self) -> EntityKind {
        match self {
            Self::Test(_) => EntityKind::Test,
            Self::Job(_) => EntityKind::Job,
        }
    }

    /// The filters this listing actually selected, in the order the entity declares
    /// them: the order their conditions bind, which the count and the page share.
    fn selected(&self) -> Vec<Filter<'_>> {
        let mut selected = Vec::new();
        match self {
            Self::Test(filters) => {
                if let Some(file) = filters.file.as_deref().filter(|file| !file.is_empty()) {
                    selected.push(Filter::File(file));
                }
                if let Some(category) = filters.category {
                    selected.push(Filter::Category(category));
                }
                if let Some(quarantined) = filters.quarantined {
                    selected.push(Filter::Quarantined(quarantined));
                }
                if let Some(acknowledged) = filters.acknowledged {
                    selected.push(Filter::Acknowledged(acknowledged));
                }
                if filters.broken {
                    selected.push(Filter::Broken);
                }
                if filters.new {
                    selected.push(Filter::New);
                }
            }
            Self::Job(filters) => {
                if let Some(pipeline) = filters.pipeline.as_deref() {
                    selected.push(Filter::Pipeline(pipeline));
                }
                if let Some(acknowledged) = filters.acknowledged {
                    selected.push(Filter::Acknowledged(acknowledged));
                }
            }
        }
        let (q, has_issue, new_within_days) = match self {
            Self::Test(filters) => (
                filters.q.as_deref(),
                filters.has_issue,
                filters.new_within_days,
            ),
            Self::Job(filters) => (
                filters.q.as_deref(),
                filters.has_issue,
                filters.new_within_days,
            ),
        };
        if let Some(text) = q.filter(|text| !text.is_empty()) {
            selected.push(Filter::Search(text));
        }
        if let Some(wanted) = has_issue {
            selected.push(Filter::HasIssue(wanted));
        }
        if let Some(days) = new_within_days {
            selected.push(Filter::NewWithinDays(days));
        }
        selected
    }
}

/// One leaderboard request: what it covers, how it is paged, and the entity's own
/// filters.
///
/// A listing names one entity through its `filters`, so the shared options and the
/// per-entity clauses cannot be mixed between boards.
#[derive(Debug, Clone)]
pub struct Listing {
    /// The Repos, and the Project within one Repo, the listing covers.
    pub scope: Scope,
    /// The paging, sorting and searching the request asks for.
    pub options: ListOptions,
    /// The entity's own filters, in the shape its arm holds.
    pub filters: EntityFilters,
}

/// What a listing answered: the entity's own page shape.
///
/// `untagged` means the wire is the wrapped page exactly, so a door that lists
/// Tests answers the same `TestPage` body it always did; the variant is settled by
/// the board that ran, and no handler has to guess.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum ListingPage {
    /// A page of Tests, in the Tests leaderboard shape.
    Test(TestPage),
    /// A page of Jobs, in the Jobs leaderboard shape.
    Job(JobPage),
}

/// The rows of a [`ListingPage`], in the shape of the entity its page is for.
///
/// `untagged` makes it serialize as the bare array, which is what a listing tool
/// shapes; a door that answers the whole page serializes [`ListingPage`] itself.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(untagged)]
pub enum ListingItems<'a> {
    /// The Tests of a Tests page.
    Test(&'a [TestOut]),
    /// The Jobs of a Jobs page.
    Job(&'a [JobOut]),
}

impl ListingPage {
    /// The page's rows, for a caller that shapes them without asking which board ran.
    #[must_use]
    pub fn items(&self) -> ListingItems<'_> {
        match self {
            Self::Test(page) => ListingItems::Test(&page.items),
            Self::Job(page) => ListingItems::Job(&page.items),
        }
    }
}

/// Reads each row into its response shape, with the score it had a week ago.
///
/// The past scores are one query for the whole page, whatever its size.
async fn read_items<T>(
    db: &impl ConnectionTrait,
    kind: EntityKind,
    rows: &[QueryResult],
    settings: &ReadSettings,
    out: impl Fn(&QueryResult, Option<Trend>) -> Result<T, DbError>,
) -> Result<Vec<T>, DbError> {
    let ids: Vec<i32> = rows
        .iter()
        .map(|row| get::<i32>(row, "id"))
        .collect::<Result<_, _>>()?;
    let past = score_history::past_scores(db, kind, &ids, settings.today()).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let id: i32 = get(row, "id")?;
        let score = score(get(row, "flakiness_score")?, "flakiness_score")?;
        items.push(out(row, trend_for(score.as_f64(), past.get(&id).copied()))?);
    }
    Ok(items)
}

/// The leaderboard, for whichever entity the listing names in its filters.
///
/// This is the one entry point both boards answer: it scopes the query, hands the
/// listing's filters to the shared engine — which asks each selected filter for its
/// join and its condition — so a filter's rule is written once, in
/// `Filter::condition`, and never here.
///
/// The page it answers names the paging and the order the engine applied, which is
/// what an option left `None` resolved to, not what the listing carried.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn list(
    db: &impl ConnectionTrait,
    listing: &Listing,
    settings: &ReadSettings,
) -> Result<ListingPage, DbError> {
    let descriptor = entity(listing.filters.kind());
    let mut filter = Binds::default();
    apply_scope(&listing.scope, descriptor, &mut filter);
    let options = &listing.options;
    let page = Board {
        entity: descriptor,
        options,
        filter,
        filters: &listing.filters,
        settings,
        tier: TierFilter::of(options, &listing.filters),
        today: settings.today(),
        impact_since: impact_since(settings),
    }
    .run(db)
    .await?;
    Ok(match descriptor.kind {
        EntityKind::Test => ListingPage::Test(TestPage {
            items: read_items(db, EntityKind::Test, &page.rows, settings, |row, trend| {
                test_out(row, settings, trend)
            })
            .await?,
            total: page.total,
            page: page.page,
            page_size: page.page_size,
        }),
        EntityKind::Job => ListingPage::Job(JobPage {
            items: read_items(db, EntityKind::Job, &page.rows, settings, |row, trend| {
                job_out(row, trend)
            })
            .await?,
            total: page.total,
            page: page.page,
            page_size: page.page_size,
        }),
    })
}

/// The dashboard's headline counts for the Tests in scope.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn summary(
    db: &impl ConnectionTrait,
    scope: &Scope,
    settings: &ReadSettings,
) -> Result<SummaryOut, DbError> {
    let threshold = settings.flake_threshold;
    let today = settings.today();
    let counts = test_counts(db, scope).await?;
    let new_flaky = new_flaky_count(db, entity(EntityKind::Test), threshold, today, |binds| {
        apply_scope(scope, entity(EntityKind::Test), binds);
    })
    .await?;
    let (executions_30d, failures_30d) =
        window_sums(db, entity(EntityKind::Test), today, |binds| {
            apply_scope(scope, entity(EntityKind::Test), binds);
        })
        .await?;
    Ok(SummaryOut {
        total_tests: counts.total,
        flaky_tests: counts.flaky,
        suspect_tests: counts.suspect,
        confirmed_flaky_tests: counts.proven,
        new_flaky_7d: new_flaky,
        total_runs: counts.total_runs,
        executions_30d,
        failures_30d,
        flake_threshold: threshold,
        category_counts: category_counts(db, scope).await?,
    })
}

/// The four headline counts of one entity, in scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct HeadlineCounts {
    /// Every row in scope.
    total: i64,
    /// Rows whose stored flaky state is set.
    flaky: i64,
    /// Rows above zero that are not flaky.
    suspect: i64,
    /// Rows with at least one Proven flake.
    proven: i64,
}

/// The four headline counts of `entity`, over the rows its `scope` leaves.
///
/// The scope binds into a fresh [`Binds`], so its first placeholder is `$1` and
/// the statement needs no renumbering. `what` names the query in the error a
/// statement that answered nothing gives.
async fn headline_counts(
    db: &impl ConnectionTrait,
    entity: &'static Entity,
    what: &str,
    scope: impl FnOnce(&mut Binds),
) -> Result<HeadlineCounts, DbError> {
    let mut counts = Binds::new();
    scope(&mut counts);
    let counts_sql = format!(
        "SELECT count(*) AS total, \
                count(*) FILTER (WHERE {}) AS flaky, \
                count(*) FILTER (WHERE {}) AS suspect, \
                count(*) FILTER (WHERE {}.confirmed_flake_count > 0) AS confirmed \
           FROM {}{}",
        tier::flaky_only(entity.alias),
        tier::suspect(entity.alias),
        entity.alias,
        entity.tally_from,
        counts.suffix()
    );
    let row = required_one(db, counts_sql, counts.into_values(), what).await?;
    Ok(HeadlineCounts {
        total: get(&row, "total")?,
        flaky: get(&row, "flaky")?,
        suspect: get(&row, "suspect")?,
        proven: get(&row, "confirmed")?,
    })
}

/// The dashboard's tile counts and the Run count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TestCounts {
    /// Every Test in scope.
    total: i64,
    /// Tests whose stored flaky state is set.
    flaky: i64,
    /// Tests above zero that are not flaky.
    suspect: i64,
    /// Tests with at least one Proven flake.
    proven: i64,
    /// Runs in scope.
    total_runs: i64,
}

/// The four dashboard tile counts and the Run count.
///
/// The Run count reads the Runs a scope holds, not the Tests, so it is its own
/// statement rather than a column of the shared one.
async fn test_counts(db: &impl ConnectionTrait, scope: &Scope) -> Result<TestCounts, DbError> {
    let counts = headline_counts(db, entity(EntityKind::Test), "summary", |binds| {
        apply_scope(scope, entity(EntityKind::Test), binds);
    })
    .await?;
    let mut runs = Binds::new();
    scope_conditions(scope, "trr.name", "tp.name", &mut runs);
    let runs_sql = format!(
        "SELECT count(*) AS total FROM test_runs tr \
           JOIN projects tp ON tp.id = tr.project_id \
           JOIN repos trr ON trr.id = tp.repo_id{}",
        runs.suffix()
    );
    let row = required_one(db, runs_sql, runs.into_values(), "run count").await?;
    Ok(TestCounts {
        total: counts.total,
        flaky: counts.flaky,
        suspect: counts.suspect,
        proven: counts.proven,
        total_runs: get(&row, "total")?,
    })
}

/// How many rows became flaky inside [`NEW_FLAKY_DAYS`].
///
/// `filter` adds the caller's own conditions: the Test side scopes by Repo and
/// Project, and the Job side by Repo alone.
async fn new_flaky_count(
    db: &impl ConnectionTrait,
    entity: &'static Entity,
    threshold: f64,
    today: NaiveDate,
    filter: impl FnOnce(&mut Binds),
) -> Result<i64, DbError> {
    let cutoff = today - Duration::days(NEW_FLAKY_DAYS);
    let mut new_flaky = Binds::new();
    let old_point = new_flaky.embed(newest_history_join(entity.kind, entity.alias, cutoff));
    let below_threshold = new_flaky.bind(Value::from(threshold));
    new_flaky.raw(format!(
        "(past.score IS NULL OR past.score < {below_threshold})"
    ));
    filter(&mut new_flaky);
    let new_sql = format!(
        "SELECT count(*) FILTER (WHERE {}) AS new_flaky \
           FROM {}{old_point}{}",
        tier::flaky_only(entity.alias),
        entity.tally_from,
        new_flaky.suffix()
    );
    let what = format!("{}new-flaky", entity.prefix);
    let row = required_one(db, new_sql, new_flaky.into_values(), &what).await?;
    get(&row, "new_flaky")
}

/// One runner's Executions and the failures nothing explained.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RunnerCounts {
    /// Executions the runner reported.
    executions: i64,
    /// Failed Executions no failing Test explained.
    unexplained: i64,
}

/// The Executions and failures of the last [`SUMMARY_WINDOW_DAYS`].
async fn window_sums(
    db: &impl ConnectionTrait,
    entity: &'static Entity,
    today: NaiveDate,
    filter: impl FnOnce(&mut Binds),
) -> Result<(i64, i64), DbError> {
    let cutoff = today - Duration::days(SUMMARY_WINDOW_DAYS);
    let mut sums = Binds::new();
    let cutoff_placeholder = sums.bind(Value::from(cutoff));
    sums.raw(format!("h.day > {cutoff_placeholder}"));
    filter(&mut sums);
    let sums_sql = format!(
        "SELECT coalesce(sum(h.executions), 0) AS executions, \
                coalesce(sum(h.failures), 0) AS failures \
           FROM {}{}",
        entity.history_from,
        sums.suffix()
    );
    let what = format!("{}thirty-day sums", entity.prefix);
    let row = required_one(db, sums_sql, sums.into_values(), &what).await?;
    Ok((get(&row, "executions")?, get(&row, "failures")?))
}

/// Failing Executions per Failure category, for the flaky Tests in scope.
async fn category_counts(
    db: &impl ConnectionTrait,
    scope: &Scope,
) -> Result<BTreeMap<FailureCategory, i64>, DbError> {
    let mut categories = Binds::new();
    categories.raw(tier::not_stable("t"));
    categories.raw("t.failure_category IS NOT NULL");
    apply_scope(scope, entity(EntityKind::Test), &mut categories);
    let categories_sql = format!(
        "SELECT t.failure_category AS category, count(*) AS count \
           FROM test_cases t \
           JOIN projects p ON p.id = t.project_id \
           JOIN repos r ON r.id = p.repo_id{} \
          GROUP BY t.failure_category",
        categories.suffix()
    );
    let mut category_counts: BTreeMap<FailureCategory, i64> = BTreeMap::new();
    for category in FailureCategory::ALL {
        let _ = category_counts.insert(category, 0);
    }
    for row in rows(db, categories_sql, categories.into_values()).await? {
        let category = stored_category(get::<Option<String>>(&row, "category")?.as_deref());
        if let Some(category) = category {
            let _ = category_counts.insert(category, get(&row, "count")?);
        }
    }
    Ok(category_counts)
}

/// One Execution in a Test's history, with the Run facts it carries.
fn execution_out(row: &QueryResult) -> Result<ExecutionOut, DbError> {
    Ok(ExecutionOut {
        id: get(row, "id")?,
        status: execution_status(&get::<String>(row, "status")?)?,
        duration: get(row, "duration")?,
        message: get(row, "message")?,
        details: get(row, "details")?,
        created_at: timestamp(row, "created_at")?,
        commit_sha: get(row, "commit_sha")?,
        branch: get(row, "branch")?,
        ci_run_id: ci_run_id(&get::<String>(row, "ci_run_id")?, "ci_run_id")?,
        attempt: i64::from(get::<i32>(row, "attempt")?),
        failure_category: stored_category(
            get::<Option<String>>(row, "failure_category")?.as_deref(),
        ),
    })
}

/// The SQL selecting an Execution with its Run's facts.
const EXECUTION_WITH_RUN: &str = "SELECT e.id, e.status, e.duration, e.message, e.details, \
        e.created_at, r.commit_sha, r.branch, r.ci_run_id, e.attempt, e.failure_category, \
        r.ci_job_id \
   FROM test_executions e JOIN test_runs r ON r.id = e.test_run_id";

/// One day of history as the detail responses serialize it.
fn score_point(row: &score_history::ScoreHistoryRow) -> ScorePointOut {
    ScorePointOut {
        day: row.day,
        flakiness_score: row.flakiness_score,
        confirmed_flake_count: i64::from(row.confirmed_flake_count),
        executions: i64::from(row.executions),
        failures: i64::from(row.failures),
    }
}

/// One Test's detail page.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn get_test(
    db: &impl ConnectionTrait,
    test_id: i64,
    settings: &ReadSettings,
    executions_limit: i64,
) -> Result<Option<HistoryOut>, DbError> {
    let mut prefix = row_prefix(
        EntityKind::Test,
        impact_since(settings),
        ", p.root AS project_root",
    );
    let id_placeholder = prefix.bind(Value::from(test_id));
    let (sql, values) = prefix.into_parts();
    let Some(row) = one(db, format!("{sql}WHERE t.id = {id_placeholder}"), values).await? else {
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

    let exec_sql = format!(
        "{EXECUTION_WITH_RUN} \
         WHERE e.test_case_id = $1 ORDER BY e.id DESC LIMIT $2"
    );
    let execution_rows = rows(
        db,
        exec_sql,
        vec![Value::from(stored_id), Value::from(executions_limit)],
    )
    .await?;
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
    // The stored name arrived normalized at intake, so a refusal here means the
    // row holds a name this version never wrote.
    let link_scope =
        Scope::for_repo(Some(test.repo.clone())).map_err(|error| DbError::UnusableStoredValue {
            column: "name",
            what: "a lowercase owner/name",
            detail: error.to_string(),
        })?;
    let jobs = test_job_links(db, &link_scope, &ci_job_ids).await?;

    let failing_sql = "SELECT r.commit_sha, r.branch \
         FROM test_executions e JOIN test_runs r ON r.id = e.test_run_id \
        WHERE e.test_case_id = $1 AND e.status IN ('failed', 'error') \
        ORDER BY e.id DESC LIMIT 1";
    let failing = one(db, failing_sql, vec![Value::from(stored_id)]).await?;
    let (last_failing_sha, last_failing_branch) = match failing {
        Some(row) => (
            Some(get::<String>(&row, "commit_sha")?),
            Some(get::<String>(&row, "branch")?),
        ),
        None => (None, None),
    };

    let root: String = get(&row, "project_root")?;
    let location = match test.file.as_deref().filter(|file| !file.is_empty()) {
        Some(file) => Some(LocationOut {
            path: repo_path(&root, file),
            line: test.line,
            url: last_failing_sha.as_deref().map(|sha| {
                permalink(&LocationRef {
                    repo: &test.repo,
                    commit_sha: sha,
                    project_root: &root,
                    file,
                    line: test.line,
                })
            }),
        }),
        None => None,
    };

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

/// The distinct Jobs whose executions share a `ci_job_id` with these Runs, in this Repo.
///
/// A Job reaches its Repo through its Pipeline, so only the scope's Repo names
/// anything here, and this statement keeps its own `ro` alias rather than the
/// descriptor's: its `p` is the pipelines table.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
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
    let wanted: Vec<String> = ci_job_ids.iter().cloned().collect();
    let placeholders = placeholder_list(2, wanted.len());
    let sql = format!(
        "SELECT DISTINCT j.id AS job_id, p.name AS pipeline, j.name AS name \
           FROM job_executions e \
           JOIN jobs j ON j.id = e.job_id \
           JOIN pipelines p ON p.id = j.pipeline_id \
           JOIN repos ro ON ro.id = p.repo_id \
          WHERE ro.name = $1 AND e.ci_job_id IN ({placeholders}) \
          ORDER BY j.name, j.id"
    );
    let mut values = vec![Value::from(repo.to_owned())];
    values.extend(wanted.into_iter().map(Value::from));
    let mut links = Vec::new();
    for row in rows(db, sql, values).await? {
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
pub async fn latest_failure(
    db: &impl ConnectionTrait,
    test_id: i64,
) -> Result<Option<ExecutionOut>, DbError> {
    let sql = format!(
        "{EXECUTION_WITH_RUN} \
         WHERE e.test_case_id = $1 AND e.status IN ('failed', 'error') \
         ORDER BY e.id DESC LIMIT 1"
    );
    let Some(row) = one(db, sql, vec![Value::from(test_id)]).await? else {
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
async fn search(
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
async fn find_ids(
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
pub async fn find_test_ids(
    db: &impl ConnectionTrait,
    scope: &Scope,
    name: &str,
    classname: Option<&str>,
) -> Result<Vec<i64>, DbError> {
    find_ids(db, EntityKind::Test, scope, name, classname).await
}

/// One Job's detail page.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
pub async fn get_job(
    db: &impl ConnectionTrait,
    job_id: i64,
    settings: &ReadSettings,
    executions_limit: i64,
) -> Result<Option<JobHistoryOut>, DbError> {
    let mut prefix = row_prefix(EntityKind::Job, impact_since(settings), "");
    let id_placeholder = prefix.bind(Value::from(job_id));
    let (sql, values) = prefix.into_parts();
    let Some(row) = one(db, format!("{sql}WHERE j.id = {id_placeholder}"), values).await? else {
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
    let runners = runner_stats(db, stored_id, settings.score_window).await?;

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
            url: get(execution, "url")?,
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
        let Some(exec_id) = failed_ci_to_exec.get(&ci_job_id) else {
            continue;
        };
        let Some(found) = by_exec.get_mut(exec_id) else {
            continue;
        };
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
pub async fn runner_stats(
    db: &impl ConnectionTrait,
    job_id: i32,
    window: usize,
) -> Result<Vec<RunnerStatOut>, DbError> {
    let sql = format!(
        "SELECT job_executions.runner_name, job_executions.runner_labels, \
                job_executions.status, {} AS explained \
           FROM job_executions \
           JOIN jobs ON jobs.id = job_executions.job_id \
           JOIN pipelines ON pipelines.id = jobs.pipeline_id \
          WHERE job_executions.id IN (SELECT w.id FROM ({}) AS w)",
        job_execution_explained_sql(),
        job_window_ids_overall_sql()
    );
    let values = vec![
        int_array(&[job_id]),
        Value::from(i32::try_from(window).unwrap_or(i32::MAX)),
    ];
    let rows = rows(db, sql, values).await?;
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
pub async fn find_job_ids(
    db: &impl ConnectionTrait,
    scope: &Scope,
    name: &str,
    pipeline: Option<&str>,
) -> Result<Vec<i64>, DbError> {
    find_ids(db, EntityKind::Job, scope, name, pipeline).await
}

/// One execution of a failing (Test, Run) pair, as the CI run listing reads it.
#[derive(Debug, Clone)]
struct PairExecution {
    status: ExecutionStatus,
    failure_category: Option<FailureCategory>,
    message: String,
}

/// The failing Tests and failed Jobs of one CI run attempt.
///
/// The CI run belongs to its Repo through its reports, so the scope contributes
/// its Repo name and ignores any Project it names. A scope that names no Repo
/// answers what an unknown one does.
///
/// `ci_run_attempt = None` means the highest known attempt.
///
/// # Errors
///
/// Returns [`ReadError::NotFound`] for an unknown Repo, CI run or attempt, and
/// [`ReadError::Database`] when a statement fails.
pub async fn ci_run_failures(
    db: &impl ConnectionTrait,
    scope: &Scope,
    ci_run_id: &CiRunId,
    ci_run_attempt: Option<i64>,
    settings: &ReadSettings,
    limit: i64,
) -> Result<CiRunFailuresOut, ReadError> {
    let Some(name) = scope.repo() else {
        return Err(ReadError::NotFound("Repo not found".to_owned()));
    };
    let Some(repo_row) = one(
        db,
        "SELECT id, name FROM repos WHERE name = $1".to_owned(),
        vec![Value::from(name)],
    )
    .await?
    else {
        return Err(ReadError::NotFound("Repo not found".to_owned()));
    };
    let repo_id: i32 = get(&repo_row, "id")?;
    let repo_name: String = get(&repo_row, "name")?;
    let attempts = ci_run_attempts(db, repo_id, ci_run_id).await?;
    if attempts.is_empty() {
        return Err(ReadError::NotFound("CI run not found".to_owned()));
    }
    let attempt = match ci_run_attempt {
        None => attempts.iter().next_back().copied().unwrap_or(1),
        Some(attempt) => {
            let wanted = i32::try_from(attempt).unwrap_or(i32::MAX);
            if !attempts.contains(&wanted) {
                return Err(ReadError::NotFound("CI run attempt not found".to_owned()));
            }
            wanted
        }
    };
    let (failures, total) =
        ci_run_test_failures(db, repo_id, &repo_name, ci_run_id, attempt, settings, limit).await?;
    let failed_jobs = ci_run_failed_jobs(db, repo_id, &repo_name, ci_run_id, attempt).await?;
    Ok(CiRunFailuresOut {
        repo: repo_name,
        ci_run_id: ci_run_id.clone(),
        ci_run_attempt: i64::from(attempt),
        flake_threshold: settings.flake_threshold,
        reports: ci_run_report_counts(db, repo_id, ci_run_id, attempt).await?,
        total_failures: total,
        truncated: total > i64::try_from(failures.len()).unwrap_or(i64::MAX),
        failures,
        failed_jobs,
    })
}

/// Every known attempt of one CI run in one Repo (NULL counts as 1).
async fn ci_run_attempts(
    db: &impl ConnectionTrait,
    repo_id: i32,
    ci_run_id: &CiRunId,
) -> Result<BTreeSet<i32>, DbError> {
    let mut attempts = BTreeSet::new();
    let statements = [
        "SELECT DISTINCT coalesce(ci_run_attempt, 1) AS attempt FROM reports \
          WHERE repo_id = $1 AND ci_run_id = $2",
        "SELECT DISTINCT coalesce(tr.ci_run_attempt, 1) AS attempt \
           FROM test_runs tr JOIN projects p ON p.id = tr.project_id \
          WHERE p.repo_id = $1 AND tr.ci_run_id = $2",
        "SELECT DISTINCT e.ci_run_attempt AS attempt \
           FROM job_executions e \
           JOIN jobs j ON j.id = e.job_id \
           JOIN pipelines p ON p.id = j.pipeline_id \
          WHERE p.repo_id = $1 AND e.ci_run_id = $2",
    ];
    for sql in statements {
        for row in rows(
            db,
            sql,
            vec![
                Value::from(repo_id),
                Value::from(ci_run_id.as_str().to_owned()),
            ],
        )
        .await?
        {
            let _ = attempts.insert(get::<i32>(&row, "attempt")?);
        }
    }
    Ok(attempts)
}

/// Counts of both Report kinds for one Repo and CI run attempt.
async fn ci_run_report_counts(
    db: &impl ConnectionTrait,
    repo_id: i32,
    ci_run_id: &CiRunId,
    attempt: i32,
) -> Result<ReportCountsOut, DbError> {
    let sql = "SELECT status, count(*) AS count FROM reports \
                WHERE repo_id = $1 AND ci_run_id = $2 AND coalesce(ci_run_attempt, 1) = $3 \
                GROUP BY status";
    let mut counts = ReportCountsOut {
        pending: 0,
        processed: 0,
        failed: 0,
    };
    for row in rows(
        db,
        sql,
        vec![
            Value::from(repo_id),
            Value::from(ci_run_id.as_str().to_owned()),
            Value::from(attempt),
        ],
    )
    .await?
    {
        let status: String = get(&row, "status")?;
        let count: i64 = get(&row, "count")?;
        match ReportStatus::from_wire(&status) {
            Some(ReportStatus::Pending) => counts.pending = count,
            Some(ReportStatus::Processed) => counts.processed = count,
            Some(ReportStatus::Failed) => counts.failed = count,
            None => {}
        }
    }
    Ok(counts)
}

/// The failing (Test, Run) pairs of one CI run attempt, capped at `limit`.
async fn ci_run_test_failures(
    db: &impl ConnectionTrait,
    repo_id: i32,
    repo_name: &str,
    ci_run_id: &CiRunId,
    attempt: i32,
    settings: &ReadSettings,
    limit: i64,
) -> Result<(Vec<CiRunTestFailureOut>, i64), DbError> {
    let mut values = vec![
        Value::from(repo_id),
        Value::from(ci_run_id.as_str().to_owned()),
        Value::from(attempt),
    ];
    let total_sql = "SELECT count(*) AS total FROM ( \
         SELECT e.test_case_id, e.test_run_id \
           FROM test_executions e \
           JOIN test_runs tr ON tr.id = e.test_run_id \
           JOIN projects p ON p.id = tr.project_id \
          WHERE p.repo_id = $1 AND tr.ci_run_id = $2 \
            AND coalesce(tr.ci_run_attempt, 1) = $3 \
            AND e.status IN ('failed', 'error') \
          GROUP BY e.test_case_id, e.test_run_id) AS pairs";
    let count = required_one(db, total_sql, values.clone(), "CI run failure count").await?;
    let total: i64 = get(&count, "total")?;
    if total == 0 {
        return Ok((Vec::new(), 0));
    }
    values.push(Value::from(limit));
    let page_sql = "SELECT t.*, t.id AS test_id, p.name AS project_name, \
            tr.id AS run_id, tr.ci_job_id AS ci_job_id, tr.infra_suspect AS infra_suspect \
       FROM ( \
         SELECT e.test_case_id, e.test_run_id \
           FROM test_executions e \
           JOIN test_runs tr ON tr.id = e.test_run_id \
           JOIN projects p ON p.id = tr.project_id \
          WHERE p.repo_id = $1 AND tr.ci_run_id = $2 \
            AND coalesce(tr.ci_run_attempt, 1) = $3 \
            AND e.status IN ('failed', 'error') \
          GROUP BY e.test_case_id, e.test_run_id) AS pairs \
       JOIN test_cases t ON t.id = pairs.test_case_id \
       JOIN test_runs tr ON tr.id = pairs.test_run_id \
       JOIN projects p ON p.id = t.project_id \
      ORDER BY p.name, t.suite, t.classname, t.name, tr.id \
      LIMIT $4";
    let page = rows(db, page_sql, values).await?;
    let run_ids: Vec<i32> = page
        .iter()
        .map(|row| get::<i32>(row, "run_id"))
        .collect::<Result<_, _>>()?;
    let test_ids: Vec<i32> = page
        .iter()
        .map(|row| get::<i32>(row, "test_id"))
        .collect::<Result<_, _>>()?;
    let by_pair = pair_executions(db, vec![int_array(&run_ids), int_array(&test_ids)]).await?;
    let mut failures = Vec::with_capacity(page.len());
    for row in &page {
        if let Some(failure) = ci_run_failure_item(row, repo_name, &by_pair, settings)? {
            failures.push(failure);
        }
    }
    Ok((failures, total))
}

/// The Executions of each failing (Test, Run) pair, ordered by attempt then id.
async fn pair_executions(
    db: &impl ConnectionTrait,
    values: Vec<Value>,
) -> Result<BTreeMap<(i32, i32), Vec<PairExecution>>, DbError> {
    let exec_sql = "SELECT e.test_case_id, e.test_run_id, e.status, \
            e.failure_category, e.message \
       FROM test_executions e \
      WHERE e.test_run_id = ANY($1::INTEGER[]) \
        AND e.test_case_id = ANY($2::INTEGER[]) \
      ORDER BY e.attempt, e.id";
    let mut by_pair: BTreeMap<(i32, i32), Vec<PairExecution>> = BTreeMap::new();
    for row in rows(db, exec_sql, values).await? {
        let key = (
            get::<i32>(&row, "test_case_id")?,
            get::<i32>(&row, "test_run_id")?,
        );
        by_pair.entry(key).or_default().push(PairExecution {
            status: execution_status(&get::<String>(&row, "status")?)?,
            failure_category: stored_category(
                get::<Option<String>>(&row, "failure_category")?.as_deref(),
            ),
            message: get(&row, "message")?,
        });
    }
    Ok(by_pair)
}

/// One failing pair as the listing serializes it.
fn ci_run_failure_item(
    row: &QueryResult,
    repo_name: &str,
    by_pair: &BTreeMap<(i32, i32), Vec<PairExecution>>,
    settings: &ReadSettings,
) -> Result<Option<CiRunTestFailureOut>, DbError> {
    let test_id: i32 = get(row, "test_id")?;
    let run_id: i32 = get(row, "run_id")?;
    // The listing reads the pair's Executions; borrowing them keeps a 16 KB
    // Failure detail list where the map already holds it.
    let Some(executions) = by_pair.get(&(test_id, run_id)) else {
        return Ok(None);
    };
    let Some(last) = executions.last() else {
        // The pair was failing when it was counted, so it has at least one
        // Execution; a row deleted between the two reads is left out.
        return Ok(None);
    };
    let failing: Vec<&PairExecution> = executions
        .iter()
        .filter(|execution| execution.status.is_failing())
        .collect();
    let Some(last_failing) = failing.last() else {
        return Ok(None);
    };
    // The row comes from the pair query, which has no `repo_name` column, so the
    // caller's Repo name is what the issue url needs.
    let flags = test_flags(row, repo_name, settings)?;
    Ok(Some(CiRunTestFailureOut {
        test_id: id(test_id),
        project: get(row, "project_name")?,
        suite: get(row, "suite")?,
        classname: get(row, "classname")?,
        name: get(row, "name")?,
        run_id: id(run_id),
        ci_job_id: get(row, "ci_job_id")?,
        infra_suspect: get(row, "infra_suspect")?,
        status: last.status,
        failed_attempts: i64::try_from(failing.len()).unwrap_or(i64::MAX),
        failure_category: last_failing.failure_category,
        message: last_failing
            .message
            .chars()
            .take(CI_RUN_MESSAGE_MAX)
            .collect(),
        tier: flags.tier,
        flakiness_score: flags.score,
        confirmed_flake_count: i64::from(get::<i32>(row, "confirmed_flake_count")?),
        clean_streak: i64::from(get::<i32>(row, "clean_streak")?),
        fail_streak: flags.fail_streak,
        broken: flags.broken,
        quarantined: get(row, "quarantined")?,
        github_issue_number: flags.github_issue_number,
        github_issue_url: flags.github_issue_url,
        github_issue_closed: get(row, "github_issue_closed")?,
        new: flags.new,
    }))
}

/// The failed Job executions of one CI run attempt, each explained or unexplained.
async fn ci_run_failed_jobs(
    db: &impl ConnectionTrait,
    repo_id: i32,
    repo_name: &str,
    ci_run_id: &CiRunId,
    attempt: i32,
) -> Result<Vec<CiRunFailedJobOut>, DbError> {
    let sql = "SELECT e.ci_job_id AS ci_job_id, e.url AS url, j.id AS job_id, \
            j.name AS job_name, j.summary AS summary, j.flakiness_score AS flakiness_score, \
            j.flaky_since AS flaky_since, \
            j.confirmed_flake_count AS confirmed_flake_count, j.clean_streak AS clean_streak, \
            j.github_issue_number AS github_issue_number, \
            j.github_issue_closed AS github_issue_closed, \
            p.name AS pipeline_name, p.provider AS provider \
       FROM job_executions e \
       JOIN jobs j ON j.id = e.job_id \
       JOIN pipelines p ON p.id = j.pipeline_id \
      WHERE p.repo_id = $1 AND e.ci_run_id = $2 AND e.ci_run_attempt = $3 \
        AND e.status = 'failed' \
      ORDER BY p.name, j.name, e.id";
    let found = rows(
        db,
        sql,
        vec![
            Value::from(repo_id),
            Value::from(ci_run_id.as_str().to_owned()),
            Value::from(attempt),
        ],
    )
    .await?;
    let ci_job_ids: Vec<String> = found
        .iter()
        .map(|row| get::<String>(row, "ci_job_id"))
        .collect::<Result<_, _>>()?;
    let explained = explained_ci_job_ids(db, repo_id, &ci_job_ids).await?;
    let mut failed = Vec::with_capacity(found.len());
    for row in &found {
        let ci_job_id: String = get(row, "ci_job_id")?;
        let score = score(get(row, "flakiness_score")?, "flakiness_score")?;
        let flaky = optional_timestamp(row, "flaky_since")?.is_some();
        let provider: String = get(row, "provider")?;
        let issue_number: Option<i32> = get(row, "github_issue_number")?;
        let issue_number = issue_number.map(id);
        failed.push(CiRunFailedJobOut {
            job_id: id(get(row, "job_id")?),
            pipeline: get(row, "pipeline_name")?,
            name: get(row, "job_name")?,
            outcome: if explained.contains(&ci_job_id) {
                FailedJobOutcome::Explained
            } else {
                FailedJobOutcome::Unexplained
            },
            ci_job_id,
            url: get(row, "url")?,
            summary: get(row, "summary")?,
            tier: tier_for(score, flaky),
            flakiness_score: score,
            confirmed_flake_count: i64::from(get::<i32>(row, "confirmed_flake_count")?),
            clean_streak: i64::from(get::<i32>(row, "clean_streak")?),
            github_issue_number: issue_number,
            github_issue_url: job_issue_url(repo_name, &provider, issue_number),
            github_issue_closed: get(row, "github_issue_closed")?,
        });
    }
    Ok(failed)
}

#[cfg(test)]
mod tests {
    //! The small helpers' own rules, without a database.

    use super::{
        Binds, Entity, EntityFilters, EntityKind, Filter, ListOptions, NEW_FLAKY_DAYS, ReadError,
        ReadSettings, SortKey, TestListFilters, TierFilter, Value, apply_scope, entity,
        newest_history_join,
    };

    /// A clock that answers one instant, so a test can name what the fragment binds.
    /// `flakeradar-test-support` owns the same shape, but it reaches this crate as a
    /// second copy of these types, whose `Clock` a unit test cannot satisfy.
    #[derive(Debug)]
    struct StoppedClock {
        now: chrono::DateTime<chrono::FixedOffset>,
    }

    impl crate::clock::Clock for StoppedClock {
        fn now(&self) -> chrono::DateTime<chrono::FixedOffset> {
            self.now
        }
    }

    /// The instant both acknowledgement tests stop their clock at.
    fn one_instant() -> chrono::DateTime<chrono::FixedOffset> {
        chrono::DateTime::parse_from_rfc3339("2026-11-29T12:00:00+00:00")
            .expect("a written instant")
    }

    /// Settings whose clock answers `one_instant`.
    fn stopped_settings() -> ReadSettings {
        ReadSettings {
            clock: std::sync::Arc::new(StoppedClock { now: one_instant() }),
            ..ReadSettings::default()
        }
    }

    #[test]
    fn sort_keys_parse_their_spellings() {
        assert_eq!(SortKey::parse("score"), Some(SortKey::Score));
        assert_eq!(SortKey::parse("last_seen"), Some(SortKey::LastSeen));
        assert_eq!(SortKey::parse("proven"), Some(SortKey::Proven));
        assert_eq!(SortKey::parse("impact"), Some(SortKey::Impact));
        assert_eq!(SortKey::parse("name"), None);
        assert_eq!(SortKey::default(), SortKey::Score);
    }

    /// The Tests filters, in whichever state the tier case asks for.
    fn tests(change: fn(&mut TestListFilters)) -> EntityFilters {
        let mut filters = TestListFilters::default();
        change(&mut filters);
        EntityFilters::Test(filters)
    }

    #[test]
    fn the_tier_filter_table_names_every_state_the_options_can_be_in() {
        let options = |change: fn(&mut ListOptions)| {
            let mut options = ListOptions::default();
            change(&mut options);
            options
        };
        let no_filters = tests(|_| {});
        // The stable-hiding default.
        assert_eq!(
            TierFilter::of(&options(|_| {}), &no_filters),
            TierFilter::AboveZero
        );
        // `include_stable` shows everything.
        assert_eq!(
            TierFilter::of(
                &options(|options| options.include_stable = true),
                &no_filters
            ),
            TierFilter::All
        );
        // A search shows everything, because the caller narrowed it already.
        assert_eq!(
            TierFilter::of(
                &options(|_| {}),
                &tests(|filters| filters.q = Some("checkout".to_owned()))
            ),
            TierFilter::All
        );
        // An empty search is no search: the default still hides stable rows.
        assert_eq!(
            TierFilter::of(
                &options(|_| {}),
                &tests(|filters| filters.q = Some(String::new()))
            ),
            TierFilter::AboveZero
        );
        // Quarantine and broken filters keep the stable rows they selected.
        assert_eq!(
            TierFilter::of(
                &options(|_| {}),
                &tests(|filters| {
                    filters.quarantined = Some(true);
                    filters.broken = true;
                })
            ),
            TierFilter::All
        );
        // Listing the unacknowledged does not: those are rows like any other.
        assert_eq!(
            TierFilter::of(
                &options(|_| {}),
                &tests(|filters| filters.acknowledged = Some(false))
            ),
            TierFilter::AboveZero
        );
        // The flaky-only listing needs no stable rows and outranks every other rule.
        assert_eq!(
            TierFilter::of(
                &options(|options| {
                    options.flaky_only = true;
                    options.include_stable = true;
                }),
                &tests(|filters| filters.new = true)
            ),
            TierFilter::FlakyOnly
        );
        // The "became flaky recently" window is flaky-only too, whether or not
        // the caller's options asked for stable rows: this is the state of the
        // `top_flaky` tool with `include_suspect` set, where the window alone
        // decides the tier.
        assert_eq!(
            TierFilter::of(
                &options(|_| {}),
                &tests(|filters| filters.new_within_days = Some(NEW_FLAKY_DAYS))
            ),
            TierFilter::FlakyOnly
        );
    }

    #[test]
    fn a_filter_states_its_condition_for_whichever_alias_the_entity_has() {
        let now = one_instant();
        let settings = stopped_settings();
        let built = |filter: &Filter<'_>, entity: &'static Entity| {
            let mut binds = Binds::default();
            filter.condition(entity, &mut binds, &settings);
            binds
        };
        let live = Filter::Acknowledged(true);
        let tests = built(&live, entity(EntityKind::Test));
        let jobs = built(&live, entity(EntityKind::Job));
        // One row states the acknowledgement comparison for both boards, so the
        // two built strings are asserted against each other: the alias is the
        // only difference, and the condition's text is never spelled per entity.
        assert_eq!(
            tests.suffix(),
            jobs.suffix().replace("j.", "t."),
            "the alias is the only difference the row leaves between the two boards"
        );
        assert!(
            tests.suffix().ends_with("acknowledged_until > $1"),
            "{}",
            tests.suffix()
        );
        assert_eq!(
            tests.values(),
            [Value::from(now)].as_slice(),
            "the fragment carries the clock's instant as its one value"
        );

        let lapsed = built(&Filter::Acknowledged(false), entity(EntityKind::Test));
        assert_eq!(
            lapsed.suffix(),
            " WHERE (t.acknowledged_until IS NULL OR t.acknowledged_until <= $1)",
            "the absent-or-lapsed rule keeps its parentheses and its one placeholder"
        );
        assert_eq!(
            lapsed.values(),
            [Value::from(now)].as_slice(),
            "the instant is the only value the repeated clause needs"
        );
    }

    /// The acknowledgement condition brings its own bound value, so it joins the
    /// statement where a bind of the builder's would have landed: renumbered to the
    /// next placeholder the builder has not spent, with its value after the earlier
    /// filter's.
    #[test]
    fn the_acknowledged_filter_binds_its_instant_after_the_earlier_filters() {
        let now = one_instant();
        let settings = stopped_settings();
        let mut binds = Binds::default();
        Filter::File("a.rs").condition(entity(EntityKind::Test), &mut binds, &settings);
        Filter::Acknowledged(true).condition(entity(EntityKind::Test), &mut binds, &settings);
        assert!(
            binds.suffix().ends_with("AND t.acknowledged_until > $2"),
            "{}",
            binds.suffix()
        );
        assert_eq!(
            binds.values(),
            [Value::from("%a.rs%"), Value::from(now)].as_slice(),
            "the instant follows the pattern it was added after"
        );
    }

    /// The broken filter brings its own bound, so it joins the statement where a
    /// bind of the builder's would have landed: renumbered to the next placeholder
    /// the builder has not spent, with its value after the earlier filter's.
    #[test]
    fn the_broken_filter_binds_in_the_order_the_filters_came_in() {
        let built = |streak: i64| {
            let settings = ReadSettings {
                broken_streak: streak,
                ..ReadSettings::default()
            };
            let mut binds = Binds::default();
            Filter::File("a.rs").condition(entity(EntityKind::Test), &mut binds, &settings);
            Filter::Broken.condition(entity(EntityKind::Test), &mut binds, &settings);
            Filter::Pipeline("ci").condition(entity(EntityKind::Test), &mut binds, &settings);
            binds
        };
        // The smallest bound the caller passes is 1: `0` disables detection.
        let enabled = built(1);
        assert!(
            enabled
                .suffix()
                .ends_with("t.fail_streak >= $2 AND p.name = $3"),
            "{}",
            enabled.suffix()
        );
        assert_eq!(
            enabled.values(),
            [
                Value::from("%a.rs%"),
                Value::from(1_i64),
                Value::from("ci".to_owned())
            ]
            .as_slice(),
            "the broken streak sits between the pattern and the Pipeline name"
        );

        let disabled = built(0);
        assert!(
            disabled.suffix().ends_with("FALSE AND p.name = $2"),
            "{}",
            disabled.suffix()
        );
        assert_eq!(
            disabled.values(),
            [Value::from("%a.rs%"), Value::from("ci".to_owned())].as_slice(),
            "a disabled bound adds no value, so the Pipeline keeps the earlier number"
        );
    }

    #[test]
    fn a_scope_reads_back_only_what_its_constructor_accepted() {
        let scope = super::Scope::new(Some("acme/app".to_owned()), Some("backend".to_owned()))
            .expect("a scope");
        assert_eq!(scope.repo(), Some("acme/app"));
        assert_eq!(scope.project(), Some("backend"));
        let empty = super::Scope::default();
        assert_eq!(empty.repo(), None);
        assert_eq!(empty.project(), None);
        // Test and Job flows build a scope from a Repo and a Project name, and the
        // fields are private, so a Project cannot be set without a Repo from outside
        // this module.
        let repo_only = super::Scope::new(Some("acme/app".to_owned()), None).expect("a scope");
        assert_eq!(repo_only.repo(), Some("acme/app"));
        assert_eq!(repo_only.project(), None);
    }

    #[test]
    fn a_scope_without_a_repo_refuses_a_project() {
        let error = super::Scope::new(None, Some("backend".to_owned()))
            .expect_err("a Project without a Repo is refused");
        assert_eq!(error, super::ScopeError::ProjectWithoutRepo);
        assert_eq!(error.to_string(), "project filter requires repo");
        let boxed: Box<dyn std::error::Error> = Box::new(error);
        assert_eq!(boxed.to_string(), "project filter requires repo");
    }

    #[test]
    fn a_scope_normalizes_the_names_it_is_given() {
        let scope = super::Scope::new(Some(" Acme/App ".to_owned()), Some(" Web ".to_owned()))
            .expect("a padded mixed-case pair still names rows");
        assert_eq!(scope.repo(), Some("acme/app"));
        assert_eq!(scope.project(), Some("web"));
    }

    #[test]
    fn an_absent_project_stays_absent_while_a_blank_one_is_default() {
        // `None` means "no narrowing — the whole Repo", so the rule that maps a
        // blank name to `default` must never be reached for it.
        let whole_repo = super::Scope::new(Some("acme/app".to_owned()), None).expect("a scope");
        assert_eq!(whole_repo.project(), None);
        assert_eq!(
            whole_repo,
            super::Scope::for_repo(Some("acme/app".to_owned())).expect("a scope")
        );

        let blank = super::Scope::new(Some("acme/app".to_owned()), Some(String::new()))
            .expect("a blank Project is the Project rule's own fallback");
        assert_eq!(blank.project(), Some("default"));
    }

    #[test]
    fn a_refused_name_answers_with_the_rule_and_the_value_as_given() {
        // These are the sentences both front doors publish, so they are pinned as
        // text rather than read back out of `identity.rs`.
        for (built, expected) in [
            (
                super::Scope::new(Some("acme".to_owned()), None),
                "repo must look like 'owner/name', got 'acme'",
            ),
            (
                super::Scope::new(Some("acme/app".to_owned()), Some("@@!".to_owned())),
                "project must be 1-100 chars of a-z, 0-9, '.', '_' or '-', got '@@!'",
            ),
        ] {
            let error = built.expect_err("a name outside its rule is refused");
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn a_bad_repo_beats_a_bad_project_and_the_pair_rule_is_checked_last() {
        let error = super::Scope::new(Some(" Bad Repo ".to_owned()), Some("@@!".to_owned()))
            .expect_err("both names break their rule");
        assert!(matches!(error, super::ScopeError::RepoName(_)));
        assert_eq!(
            error.to_string(),
            "repo must look like 'owner/name', got ' Bad Repo '"
        );

        // A normalized Project is still a named Project, so it reaches the pair rule.
        let error = super::Scope::new(None, Some(String::new()))
            .expect_err("a Project without a Repo is refused");
        assert_eq!(error, super::ScopeError::ProjectWithoutRepo);
    }

    #[test]
    fn a_repo_only_scope_names_no_project() {
        let scope =
            super::Scope::for_repo(Some(" Acme/App ".to_owned())).expect("a Job-shaped scope");
        assert_eq!(scope.repo(), Some("acme/app"));
        assert_eq!(scope.project(), None);
    }

    /// The scope columns live on the descriptor, so a statement never spells them.
    #[test]
    fn each_descriptor_names_the_columns_a_scope_binds() {
        assert_eq!(entity(EntityKind::Test).scope_repo, "r.name");
        assert_eq!(entity(EntityKind::Test).scope_project, Some("p.name"));
        assert_eq!(entity(EntityKind::Job).scope_repo, "r.name");
        assert_eq!(
            entity(EntityKind::Job).scope_project,
            None,
            "a Jobs statement's `p` is the pipelines table, so it has no Project column"
        );
    }

    /// A `Scope` can name a Project without a caller knowing which entity reads it,
    /// so the Job descriptor is what keeps a Project bind out of a Jobs statement.
    #[test]
    fn a_project_never_binds_for_the_job_entity() {
        let scope = super::Scope::new(Some("acme/app".to_owned()), Some("backend".to_owned()))
            .expect("a full scope");
        let mut jobs = Binds::new();
        apply_scope(&scope, entity(EntityKind::Job), &mut jobs);
        assert_eq!(
            jobs.suffix(),
            " WHERE r.name = $1",
            "the Job descriptor names no Project column, so the Project binds nothing"
        );
        assert_eq!(jobs.values(), [Value::from("acme/app")].as_slice());

        // The same scope on the Test entity keeps both conditions, Repo first.
        let mut tests = Binds::new();
        apply_scope(&scope, entity(EntityKind::Test), &mut tests);
        assert_eq!(tests.suffix(), " WHERE r.name = $1 AND p.name = $2");
        assert_eq!(
            tests.values(),
            [Value::from("acme/app"), Value::from("backend")].as_slice()
        );
    }

    /// The folded scope takes the placeholders it took when the search and the id
    /// lookup wrote the binds by hand: after the statement's own leading binds and
    /// before its trailing ones.
    #[test]
    fn a_scope_takes_the_placeholders_between_the_statement_s_own_binds() {
        let full = super::Scope::new(Some("acme/app".to_owned()), Some("backend".to_owned()))
            .expect("a full scope");
        // `search`: the pattern first, then the scope, then the limit.
        let mut search = Binds::new();
        search.condition((entity(EntityKind::Test).search)("login"));
        apply_scope(&full, entity(EntityKind::Test), &mut search);
        assert_eq!(
            search.bind(Value::from(20_i64)),
            "$4",
            "the limit is the fourth"
        );

        // `find_ids`: the scope, then the name and the narrowing column.
        let mut lookup = Binds::new();
        apply_scope(&full, entity(EntityKind::Test), &mut lookup);
        lookup.eq("t.name", Value::from("test_login".to_owned()));
        assert!(
            lookup
                .suffix()
                .ends_with("r.name = $1 AND p.name = $2 AND t.name = $3"),
            "{}",
            lookup.suffix()
        );

        // A Repo-only scope leaves the Project bind out, and an empty scope adds
        // nothing at all, so nothing panics and no default name is invented.
        let mut repo_only = Binds::new();
        apply_scope(
            &super::Scope::for_repo(Some("acme/app".to_owned())).expect("a Repo-only scope"),
            entity(EntityKind::Test),
            &mut repo_only,
        );
        assert_eq!(repo_only.suffix(), " WHERE r.name = $1");
        let mut empty = Binds::new();
        apply_scope(
            &super::Scope::default(),
            entity(EntityKind::Test),
            &mut empty,
        );
        assert_eq!(empty.suffix(), "", "an unnamed scope narrows nothing");
        assert_eq!(empty.values(), Vec::<Value>::new());
    }

    #[test]
    fn the_new_flaky_window_binds_its_cut_off_day() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 1, 20).expect("a day");
        let cutoff = today - chrono::Duration::days(NEW_FLAKY_DAYS);
        let join = newest_history_join(EntityKind::Test, "t", cutoff);
        assert!(join.sql().contains("h.day <= $1::DATE"), "{}", join.sql());
        assert!(
            join.sql().contains("h.test_case_id = t.id"),
            "{}",
            join.sql()
        );
        assert_eq!(join.values(), [Value::from(cutoff)].as_slice());
    }

    /// The three filters both leaderboards share state their own condition, and the
    /// window states its own join: the texts `Board::run` used to write itself.
    #[test]
    fn the_shared_filters_state_their_own_condition_and_join() {
        let settings = ReadSettings {
            flake_threshold: 0.5,
            ..ReadSettings::default()
        };
        let today = chrono::NaiveDate::from_ymd_opt(2026, 1, 20).expect("a day");
        // One round of what `Board::run` asks of a filter: its join, then its
        // condition, both through the same builder.
        let built = |filter: &Filter<'_>, kind: EntityKind| {
            let mut binds = Binds::default();
            let join = filter.join(entity(kind), today, &mut binds);
            filter.condition(entity(kind), &mut binds, &settings);
            (join.unwrap_or_default(), binds)
        };

        // The window answers the lateral the board's own tile builds, at the day
        // `NEW_FLAKY_DAYS` back from today, and the past-score comparison.
        let window = Filter::NewWithinDays(NEW_FLAKY_DAYS);
        let (join, binds) = built(&window, EntityKind::Test);
        let cutoff = today - chrono::Duration::days(NEW_FLAKY_DAYS);
        assert!(join.contains("h.day <= $1::DATE"), "{join}");
        assert!(join.contains("h.test_case_id = t.id"), "{join}");
        assert!(
            binds
                .suffix()
                .ends_with("(past.score IS NULL OR past.score < $2)"),
            "{}",
            binds.suffix()
        );
        assert_eq!(
            binds.values(),
            [Value::from(cutoff), Value::from(0.5_f64)].as_slice(),
            "the cut-off day comes with the join and the threshold with the condition"
        );
        // Every other variant needs no join of its own.
        assert!(
            Filter::Search("ci")
                .join(entity(EntityKind::Test), today, &mut Binds::default())
                .is_none(),
            "the search joins nothing"
        );
        assert!(
            Filter::HasIssue(true)
                .join(entity(EntityKind::Job), today, &mut Binds::default())
                .is_none(),
            "the issue filter joins nothing"
        );

        // The search is the entity's own fragment, and the issue filter names the
        // entity's own column: neither text is spelled here.
        for kind in [EntityKind::Test, EntityKind::Job] {
            let (join, binds) = built(&Filter::Search("ci"), kind);
            let fragment = (entity(kind).search)("ci");
            assert!(join.is_empty(), "the search joins nothing");
            assert_eq!(binds.suffix(), format!(" WHERE {}", fragment.sql()));
            assert_eq!(binds.values(), fragment.values());

            let (_, live) = built(&Filter::HasIssue(true), kind);
            assert_eq!(
                live.suffix(),
                format!(" WHERE {} IS NOT NULL", entity(kind).issue_column)
            );
            let (_, absent) = built(&Filter::HasIssue(false), kind);
            assert_eq!(
                absent.suffix(),
                format!(" WHERE {} IS NULL", entity(kind).issue_column)
            );
        }
        assert!(
            built(&Filter::Search("ci"), EntityKind::Test)
                .1
                .suffix()
                .contains("t.classname ILIKE"),
            "the Tests search reads the Test's columns"
        );
        assert!(
            built(&Filter::HasIssue(true), EntityKind::Test)
                .1
                .suffix()
                .contains("t.github_issue_number"),
            "the Tests issue filter names the Test's own column"
        );
    }

    /// The shared filters follow the entity's own in `selected`, and an empty
    /// search is no filter at all.
    #[test]
    fn the_shared_filters_follow_their_entitys_own() {
        // None of the three hides a stable row it did not select, and only the
        // window forces the flaky-only tier.
        for filter in [
            Filter::Search("ci"),
            Filter::HasIssue(true),
            Filter::NewWithinDays(NEW_FLAKY_DAYS),
        ] {
            assert!(
                !filter.keeps_stable_rows(),
                "a shared filter hides no stable row it did not select"
            );
            assert_eq!(
                filter.forces_flaky_only(),
                matches!(filter, Filter::NewWithinDays(_)),
                "only the window is flaky-only"
            );
        }
        let settings = ReadSettings {
            flake_threshold: 0.5,
            ..ReadSettings::default()
        };
        let today = chrono::NaiveDate::from_ymd_opt(2026, 1, 20).expect("a day");
        let conditions = |q: &str| {
            let filters = EntityFilters::Test(TestListFilters {
                file: Some("a.rs".to_owned()),
                q: Some(q.to_owned()),
                has_issue: Some(true),
                new_within_days: Some(NEW_FLAKY_DAYS),
                ..TestListFilters::default()
            });
            let mut binds = Binds::default();
            let mut joins = String::new();
            for selected in filters.selected() {
                if let Some(join) = selected.join(entity(EntityKind::Test), today, &mut binds) {
                    joins.push_str(&join);
                }
                selected.condition(entity(EntityKind::Test), &mut binds, &settings);
            }
            assert!(!joins.is_empty(), "the window brings its join");
            binds
                .suffix()
                .trim_start_matches(" WHERE ")
                .split(" AND ")
                .map(str::to_owned)
                .collect::<Vec<String>>()
        };
        let selected = conditions("checkout");
        assert_eq!(selected.len(), 4, "{}", selected.join(" | "));
        assert!(selected[0].starts_with("t.file ILIKE"), "{}", selected[0]);
        assert!(selected[1].starts_with("(t.name ILIKE"), "{}", selected[1]);
        assert_eq!(
            selected[2], "t.github_issue_number IS NOT NULL",
            "the issue filter follows the search"
        );
        assert!(
            selected[3].starts_with("(past.score IS NULL"),
            "{}",
            selected[3]
        );
        let empty = conditions("");
        assert_eq!(
            empty.len(),
            3,
            "an empty search adds no condition: {}",
            empty.join(" | ")
        );
        assert!(
            !empty.iter().any(|text| text.contains("t.classname")),
            "{}",
            empty.join(" | ")
        );
    }

    #[test]
    fn read_settings_describe_themselves_without_the_clock() {
        let settings = ReadSettings::default();
        let described = format!("{settings:?}");
        assert!(described.contains("flake_threshold"));
        assert!(described.contains("broken_streak"));
        assert!(described.contains("score_window"));
        assert!(!described.contains("clock"));
    }

    #[test]
    fn a_read_error_prints_its_detail() {
        let error = ReadError::from(super::DbError::Database(sea_orm::DbErr::RecordNotFound(
            "a missing row".to_owned(),
        )));
        assert!(error.to_string().contains("a missing row"));
        assert_eq!(
            ReadError::NotFound("Repo not found".to_owned()).to_string(),
            "Repo not found"
        );
    }
}
