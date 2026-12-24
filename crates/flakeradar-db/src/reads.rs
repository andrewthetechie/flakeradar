//! The read services the REST routes and the MCP server share.
//!
//! Every function takes the connection and returns a DTO from `flakeradar-core`,
//! so both front doors expose exactly the same data. The statements keep the
//! shapes the spike proved, including the `LATERAL ... LIMIT` lookups the
//! leaderboard filters with, so a plan that reads them one row at a time stays.
//!
//! Each family lives in its own submodule — `board` the leaderboard listings,
//! `test_cases` the Test reads, `jobs` the Job reads and runner statistics, and
//! `ci_runs` the CI-run listings — and this root holds what all four share: the
//! window and limit constants, [`ReadSettings`], [`Scope`], [`ReadError`], the
//! scope conditions both front doors build, and the row readers a detail
//! response embeds. Every public name is re-exported here, so a caller keeps
//! writing `reads::get_test` no matter which submodule serves it.

// Rust guideline compliant 2026-07-21

use chrono::NaiveDate;
use flakeradar_core::{
    auth::Scope as AccessScope, defaults, dto::ExecutionOut, dto::ScorePointOut,
    identity::IdentityError, identity::normalize_project, identity::normalize_repo,
    model::EntityKind,
};
use sea_orm::{QueryResult, Value};

use crate::clock::SharedClock;
use crate::entity::{Entity, stored_category};
use crate::error::DbError;
use crate::score_history;
use crate::sql::{Binds, Fragment, ci_run_id, execution_status, get, text_array, timestamp};

mod board;
mod ci_runs;
mod jobs;
mod test_cases;

#[doc(inline)]
pub use board::{
    EntityFilters, JobListFilters, ListOptions, Listing, ListingItems, ListingPage, SortKey,
    TestListFilters, list, list_repos, summary,
};
#[doc(inline)]
pub use ci_runs::ci_run_failures;
#[doc(inline)]
pub use jobs::{find_job_ids, get_job, job_summary, runner_stats, search_jobs};
#[doc(inline)]
pub use test_cases::{find_test_ids, get_test, latest_failure, search_tests, test_job_links};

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    repo: Option<String>,
    project: Option<String>,
    access: AccessScope,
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
        Ok(Self {
            repo,
            project,
            access: AccessScope::All,
        })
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

    /// The Repo's `owner/name` or `group/subgroup/name`, when the scope names one.
    #[must_use]
    pub fn repo(&self) -> Option<&str> {
        self.repo.as_deref()
    }

    /// The Project's name, which a scope only holds beside a Repo.
    #[must_use]
    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    /// A query scope carrying only an Access Scope and no Repo or Project
    /// filter, for reads that name a row by id.
    #[must_use]
    pub fn for_access(access: AccessScope) -> Self {
        Self {
            repo: None,
            project: None,
            access,
        }
    }

    /// Replaces the Access Scope this query enforces.
    #[must_use]
    pub fn with_access(mut self, access: AccessScope) -> Self {
        self.access = access;
        self
    }

    /// The Access Scope every query built from this value enforces.
    #[must_use]
    pub fn access(&self) -> &AccessScope {
        &self.access
    }
}

/// Why a [`Scope`] cannot be built.
///
/// The two identity variants render the rules' own sentences, with the value as
/// it was given, because that is what both front doors publish for a bad name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScopeError {
    /// The Repo name is not a lowercase path of two or more parts.
    #[error(transparent)]
    RepoName(IdentityError),
    /// The Project name is not 1–100 lowercase characters.
    #[error(transparent)]
    ProjectName(IdentityError),
    /// A Project name is unique only within its Repo, so a Project needs one.
    #[error("project filter requires repo")]
    ProjectWithoutRepo,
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

/// Adds the Caller's Access Scope filter against `repo_column`.
///
/// An all-Repos Scope adds nothing. A named Scope binds its normalized names as
/// one `TEXT[]`, and an empty named Scope adds `FALSE` so it sees nothing.
pub(crate) fn apply_access(access: &AccessScope, repo_column: &str, filter: &mut Binds) {
    match access {
        AccessScope::All => {}
        AccessScope::Repos(names) if names.is_empty() => filter.raw("FALSE"),
        AccessScope::Repos(names) => {
            let list: Vec<String> = names.iter().cloned().collect();
            let placeholder = filter.bind(text_array(&list));
            filter.raw(format!("{repo_column} = ANY({placeholder})"));
        }
    }
}

/// Adds the Scope's conditions for one entity, naming the columns its descriptor
/// holds: the Repo always, and the Project only when the entity's statements have
/// a Project column to bind. A Jobs statement names none, because its `p` is the
/// pipelines table.
pub(crate) fn apply_scope(scope: &Scope, descriptor: &Entity, filter: &mut Binds) {
    apply_access(&scope.access, descriptor.scope_repo, filter);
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

#[cfg(test)]
mod test_support {
    //! The fixtures the submodules' tests state their fragments with.

    use super::{EntityFilters, ReadSettings, TestListFilters};

    /// A clock that answers one instant, so a test can name what the fragment binds.
    /// `flakeradar-test-support` owns the same shape, but it reaches this crate as a
    /// second copy of these types, whose `Clock` a unit test cannot satisfy.
    #[derive(Debug)]
    pub(super) struct StoppedClock {
        now: chrono::DateTime<chrono::FixedOffset>,
    }

    impl crate::clock::Clock for StoppedClock {
        fn now(&self) -> chrono::DateTime<chrono::FixedOffset> {
            self.now
        }
    }

    /// The instant both acknowledgement tests stop their clock at.
    pub(super) fn one_instant() -> chrono::DateTime<chrono::FixedOffset> {
        chrono::DateTime::parse_from_rfc3339("2026-11-29T12:00:00+00:00")
            .expect("a written instant")
    }

    /// Settings whose clock answers `one_instant`.
    pub(super) fn stopped_settings() -> ReadSettings {
        ReadSettings {
            clock: std::sync::Arc::new(StoppedClock { now: one_instant() }),
            ..ReadSettings::default()
        }
    }

    /// The Tests filters, in whichever state the tier case asks for.
    pub(super) fn tests(change: fn(&mut TestListFilters)) -> EntityFilters {
        let mut filters = TestListFilters::default();
        change(&mut filters);
        EntityFilters::Test(filters)
    }
}

#[cfg(test)]
mod tests {
    //! The small helpers' own rules, without a database.

    use crate::entity::entity;

    use super::{
        Binds, EntityKind, NEW_FLAKY_DAYS, ReadError, ReadSettings, Value, apply_scope,
        newest_history_join,
    };

    #[test]
    fn a_scope_reads_back_only_what_its_constructor_accepted() {
        let scope = super::Scope::new(Some("acme/app".to_owned()), Some("backend".to_owned()))
            .expect("a scope");
        assert_eq!(scope.repo(), Some("acme/app"));
        assert_eq!(scope.project(), Some("backend"));
        let empty = super::Scope::for_access(flakeradar_core::auth::Scope::all());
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
                "repo must look like 'owner/name' or 'group/subgroup/name', got 'acme'",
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
            "repo must look like 'owner/name' or 'group/subgroup/name', got ' Bad Repo '"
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
            &super::Scope::for_access(flakeradar_core::auth::Scope::all()),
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
