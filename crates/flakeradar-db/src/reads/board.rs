//! The leaderboard is one engine with a descriptor per entity: the threshold
//! rule, the stable-hiding default, search, the issue filter and the new-flaky
//! window are stated once, and only an intended per-entity difference is
//! descriptor data. Both boards answer the one listing entry point with a
//! [`Listing`] of their own [`EntityFilters`], whose paging and sorting the engine
//! defaults, and each filter states its condition once too, as a method of its
//! own that takes the entity.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, NaiveDate, Utc};
use flakeradar_core::{
    classify::FailureCategory, defaults, dto::JobOut, dto::JobPage, dto::RepoOut, dto::SummaryOut,
    dto::TestOut, dto::TestPage, helpers::escape_like, helpers::trend_for, model::EntityKind,
    model::Trend,
};
use sea_orm::{ConnectionTrait, QueryResult, Value};
use serde::Serialize;

use crate::decision::DecisionKind;
use crate::entity::{
    Entity, IMPACT_COLUMNS, ISSUE_COLUMNS, entity, impact_lateral_sql, impact_since, issue_join,
    job_out, link_exists, stored_category, test_out,
};
use crate::error::DbError;
use crate::score_history;
use crate::sql::{Binds, get, one, required_one, rows, score};
use crate::tier;

use super::{
    DEFAULT_PAGE, NEW_FLAKY_DAYS, ReadSettings, SUMMARY_WINDOW_DAYS, Scope, apply_access,
    apply_scope, newest_history_join, scope_conditions,
};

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
pub(super) fn score_order() -> &'static str {
    "flakiness_score DESC, last_seen_at DESC, id"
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
                let exists = link_exists(alias, entity.kind);
                filter.raw(if *wanted {
                    exists
                } else {
                    format!("NOT {exists}")
                });
            }
            // The window compares a past Score, which has no `flaky_since`:
            // history records the score of its own day, not today's tier state.
            // `_days` is not read here; `Filter::join` builds the lateral that
            // brings in the past Score this condition compares.
            Self::NewWithinDays(_days) => {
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

/// The ordering and paging one board statement carries.
struct PageBounds {
    /// The sort order the engine answered, after its default.
    order: &'static str,
    /// The page the engine answered, after its default.
    page: i64,
    /// The page size the engine answered, after its default.
    page_size: i64,
    /// The `LIMIT`/`OFFSET` clause, with the two placeholders it bound.
    paging: String,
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

        let suffix = conditions.suffix();
        let base = format!(
            "{}{} {}{}{}{}",
            self.entity.select, IMPACT_COLUMNS, self.entity.from, joins, "", suffix
        );
        let page_base = format!(
            "{}{}{} {}{}{}{}",
            self.entity.select,
            ISSUE_COLUMNS,
            IMPACT_COLUMNS,
            self.entity.from,
            issue_join(self.entity.kind),
            joins,
            suffix
        );
        let count_sql = format!("SELECT count(*) AS total FROM ({base}) AS matches");
        let count = one(db, count_sql, conditions.values().to_vec()).await?;
        let total: i64 = match count {
            Some(row) => get(&row, "total")?,
            None => 0,
        };

        let PageBounds {
            order,
            page,
            page_size,
            paging,
        } = page_bounds(self.options, &mut conditions)?;
        let values = conditions.into_values();
        let page_sql = format!("{page_base} ORDER BY {order} {paging}");
        let rows = rows(db, page_sql, values).await?;
        Ok(BoardPage {
            rows,
            total,
            page,
            page_size,
        })
    }
}

/// Chooses the order and paging `Board::run` asks the database for.
///
/// Owns every default a caller left unnamed, and binds the page size and the
/// offset it computed onto `binds`, in that order.
///
/// # Errors
///
/// Returns [`DbError::PageOffsetTooLarge`] when the page's offset would not fit
/// an `i64`.
fn page_bounds(options: &ListOptions, binds: &mut Binds) -> Result<PageBounds, DbError> {
    let sort = options.sort.unwrap_or(SortKey::Score);
    let page = options.page.unwrap_or(DEFAULT_PAGE);
    let page_size = options.page_size.unwrap_or(defaults::DEFAULT_PAGE_SIZE);
    let order = match sort {
        SortKey::Score => score_order(),
        SortKey::LastSeen => "last_seen_at DESC, id DESC",
        SortKey::Proven => "confirmed_flake_count DESC, flakiness_score DESC, id",
        // The lateral's own output column, so the page orders it bare.
        SortKey::Impact => "impacted_runs DESC, flakiness_score DESC, id",
    };
    let limit = binds.bind(Value::from(page_size));
    // A page whose offset does not fit is an error rather than a wrapped
    // offset: the route refuses such a page, and a caller building the
    // options itself is told instead of being answered another page's rows.
    let offset_rows = page
        .saturating_sub(1)
        .checked_mul(page_size)
        .ok_or(DbError::PageOffsetTooLarge { page, page_size })?;
    let offset = binds.bind(Value::from(offset_rows));
    Ok(PageBounds {
        order,
        page,
        page_size,
        paging: format!("LIMIT {limit} OFFSET {offset}"),
    })
}

/// Every Repo with its Projects, ordered by Repo name then Project name.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "list repos", skip_all, fields(db.operation.name = "list repos"))]
pub async fn list_repos(db: &impl ConnectionTrait, scope: &Scope) -> Result<Vec<RepoOut>, DbError> {
    let mut binds = Binds::new();
    apply_access(scope.access(), "r.name", &mut binds);
    let sql = format!(
        "SELECT r.name AS repo, p.name AS project, p.root AS root \
           FROM projects p JOIN repos r ON r.id = p.repo_id{} \
          ORDER BY r.name, p.name",
        binds.suffix()
    );
    let mut repos: Vec<RepoOut> = Vec::new();
    for row in rows(db, sql, binds.into_values()).await? {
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
pub(super) async fn read_items<T>(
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
#[tracing::instrument(target = "flakeradar_otel", name = "list board", skip_all, fields(db.operation.name = "list board"))]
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
#[tracing::instrument(target = "flakeradar_otel", name = "test summary", skip_all, fields(db.operation.name = "test summary"))]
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
pub(super) struct HeadlineCounts {
    /// Every row in scope.
    pub(super) total: i64,
    /// Rows whose stored flaky state is set.
    pub(super) flaky: i64,
    /// Rows above zero that are not flaky.
    pub(super) suspect: i64,
    /// Rows with at least one Proven flake.
    pub(super) proven: i64,
}

/// The four headline counts of `entity`, over the rows its `scope` leaves.
///
/// The scope binds into a fresh [`Binds`], so its first placeholder is `$1` and
/// the statement needs no renumbering. `what` names the query in the error a
/// statement that answered nothing gives.
pub(super) async fn headline_counts(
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
    apply_access(scope.access(), "trr.name", &mut runs);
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
pub(super) async fn new_flaky_count(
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
pub(super) struct RunnerCounts {
    /// Executions the runner reported.
    pub(super) executions: i64,
    /// Failed Executions no failing Test explained.
    pub(super) unexplained: i64,
}

/// The Executions and failures of the last [`SUMMARY_WINDOW_DAYS`].
pub(super) async fn window_sums(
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

#[cfg(test)]
mod tests {
    //! The leaderboard engine's own rules, without a database.

    use sea_orm::Value;

    use crate::entity::{Entity, entity};
    use crate::error::DbError;
    use crate::reads::test_support::{one_instant, stopped_settings, tests};
    use crate::reads::{NEW_FLAKY_DAYS, ReadSettings};
    use crate::sql::Binds;
    use flakeradar_core::model::EntityKind;

    use super::{
        EntityFilters, Filter, ListOptions, SortKey, TestListFilters, TierFilter, page_bounds,
    };

    #[test]
    fn sort_keys_parse_their_spellings() {
        assert_eq!(SortKey::parse("score"), Some(SortKey::Score));
        assert_eq!(SortKey::parse("last_seen"), Some(SortKey::LastSeen));
        assert_eq!(SortKey::parse("proven"), Some(SortKey::Proven));
        assert_eq!(SortKey::parse("impact"), Some(SortKey::Impact));
        assert_eq!(SortKey::parse("name"), None);
        assert_eq!(SortKey::default(), SortKey::Score);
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
            assert!(
                live.suffix()
                    .contains("EXISTS (SELECT 1 FROM issue_links il"),
                "{}",
                live.suffix()
            );
            let (_, absent) = built(&Filter::HasIssue(false), kind);
            assert!(
                absent
                    .suffix()
                    .contains("NOT EXISTS (SELECT 1 FROM issue_links il"),
                "{}",
                absent.suffix()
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
                .contains("il.test_case_id = t.id"),
            "the Tests issue filter names the Test's own column"
        );
    }

    /// Splits a SQL condition list on the ` AND ` at parenthesis depth zero.
    fn split_top_level_and(sql: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut start = 0;
        let mut depth = 0_i32;
        let bytes = sql.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'(' => depth += 1,
                b')' => depth -= 1,
                b' ' if depth == 0 && sql.get(index..index + 5) == Some(" AND ") => {
                    parts.push(sql.get(start..index).unwrap_or_default().to_owned());
                    index += 5;
                    start = index;
                    continue;
                }
                _ => {}
            }
            index += 1;
        }
        parts.push(sql.get(start..).unwrap_or_default().to_owned());
        parts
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
            split_top_level_and(binds.suffix().trim_start_matches(" WHERE "))
        };
        let selected = conditions("checkout");
        assert_eq!(selected.len(), 4, "{}", selected.join(" | "));
        assert!(selected[0].starts_with("t.file ILIKE"), "{}", selected[0]);
        assert!(selected[1].starts_with("(t.name ILIKE"), "{}", selected[1]);
        assert!(
            selected[2].starts_with("EXISTS (SELECT 1 FROM issue_links il"),
            "the issue filter follows the search: {}",
            selected[2]
        );
        assert!(
            selected[2].contains("il.test_case_id = t.id"),
            "the issue filter names the Test's id: {}",
            selected[2]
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

    /// The arithmetic `page_bounds` took from `Board::run`: the limit is the page
    /// size and the offset the pages before this one, so the two binds differ, and
    /// a page whose offset would not fit an `i64` is refused with both numbers.
    #[test]
    fn page_bounds_binds_the_limit_then_the_offset_and_refuses_an_overflowing_page() {
        let mut binds = Binds::default();
        let bounds = page_bounds(
            &ListOptions {
                page: Some(3),
                page_size: Some(2),
                ..ListOptions::default()
            },
            &mut binds,
        )
        .expect("page 3 at 2 rows a page fits");
        assert_eq!(bounds.paging, "LIMIT $1 OFFSET $2");
        assert_eq!(
            binds.values(),
            [Value::from(2_i64), Value::from(4_i64)].as_slice(),
            "the limit is bound before the offset"
        );

        // The refusal names the page and the page size it multiplied, so the caller
        // that built the options itself learns which page the engine refused.
        for (page, page_size) in [(i64::MAX, 2), (i64::MAX, 3), (1 << 32, 1 << 32)] {
            assert_eq!(
                refused_page(page, page_size),
                Some((page, page_size)),
                "the refused page names both of its own numbers"
            );
        }
        assert_eq!(
            refused_page(3, 2),
            None,
            "the page stated above is answered rather than refused"
        );
    }

    /// The page and page size `page_bounds` refuses because their offset would not
    /// fit an `i64`, or `None` when it answers the page.
    fn refused_page(page: i64, page_size: i64) -> Option<(i64, i64)> {
        match page_bounds(
            &ListOptions {
                page: Some(page),
                page_size: Some(page_size),
                ..ListOptions::default()
            },
            &mut Binds::default(),
        )
        .err()
        {
            Some(DbError::PageOffsetTooLarge { page, page_size }) => Some((page, page_size)),
            // The page it answered: `PageOffsetTooLarge` is the only failure
            // `page_bounds` has, so no other error can arrive here.
            _ => None,
        }
    }
}
