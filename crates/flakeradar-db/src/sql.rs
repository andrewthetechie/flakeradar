//! The raw-SQL helpers every statement in this crate shares.
//!
//! PostgreSQL numbers a bind by its position, so a statement and its values
//! have to agree on one scheme. [`Binds`] is that scheme: every placeholder it
//! hands out comes with the value it names, in bind order. [`rows`], [`one`] and
//! [`required_one`] run a statement built that way, and [`get`] reads one column
//! of a row. A caller that needs a bind of its own takes the number from
//! [`Binds::bind`] rather than counting `$n` by hand. A nested piece of SQL
//! arrives as a [`Fragment`], whose own numbering [`Binds::embed`] moves to the
//! builder's when it embeds, so neither side counts placeholders. Each embed
//! offsets by the placeholders the outer has spent, so an embedded fragment
//! never collides with a number the outer named. A fragment that spent a number
//! it holds no value for agrees with no statement at all, and an embed refuses
//! it in every build profile, because the alternative is to answer text whose
//! placeholders name values no bind list holds.

// Rust guideline compliant 2026-07-21

use chrono::{DateTime, FixedOffset, Utc};
use flakeradar_core::federated::Groups;
use flakeradar_core::model::ExecutionStatus;
use flakeradar_core::types::{CiRunId, Fingerprint, Score};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, QueryResult, Statement, TryGetable, Value};
use serde_json::Value as JsonValue;

use crate::error::DbError;

/// Reads one stored Execution status.
///
/// # Errors
///
/// Returns [`DbError::UnknownExecutionStatus`] for a spelling the four
/// [`ExecutionStatus`] variants do not cover.
pub(crate) fn execution_status(text: &str) -> Result<ExecutionStatus, DbError> {
    ExecutionStatus::from_wire(text).ok_or_else(|| DbError::UnknownExecutionStatus {
        value: text.to_owned(),
    })
}

/// Reads one stored Flakiness score.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] for a number outside 0 to 1 or one that
/// is not finite, which no rule of this server writes.
pub(crate) fn score(value: f64, column: &'static str) -> Result<Score, DbError> {
    Score::new(value).map_err(|error| unusable(column, "a Flakiness score", &error.to_string()))
}

/// Reads one stored Test fingerprint.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] for text that is not 40 lowercase hex
/// characters, which is what a digest of a Test identity always is.
pub(crate) fn fingerprint(text: &str, column: &'static str) -> Result<Fingerprint, DbError> {
    Fingerprint::new(text).map_err(|error| {
        unusable(
            column,
            "a Test fingerprint (40 lowercase hex characters)",
            &error.to_string(),
        )
    })
}

/// Reads one stored CI run id.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] for an id longer than the column's 255
/// characters.
pub(crate) fn ci_run_id(text: &str, column: &'static str) -> Result<CiRunId, DbError> {
    CiRunId::new(text).map_err(|error| unusable(column, "a CI run id", &error.to_string()))
}

/// The refusal every stored-value reader gives for a value it cannot build.
fn unusable(column: &'static str, what: &'static str, detail: &str) -> DbError {
    DbError::UnusableStoredValue {
        column,
        what,
        detail: detail.to_owned(),
    }
}

/// Reads one column of a raw row.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the column is missing or has another type.
pub fn get<T: TryGetable>(row: &QueryResult, column: &str) -> Result<T, DbError> {
    row.try_get("", column)
        .map_err(|error: DbErr| DbError::Database(error))
}

/// A timestamp column read as UTC.
pub(crate) fn timestamp(row: &QueryResult, column: &str) -> Result<DateTime<Utc>, DbError> {
    let value: DateTime<FixedOffset> = get(row, column)?;
    Ok(value.with_timezone(&Utc))
}

/// An optional timestamp column read as UTC.
pub(crate) fn optional_timestamp(
    row: &QueryResult,
    column: &str,
) -> Result<Option<DateTime<Utc>>, DbError> {
    let value: Option<DateTime<FixedOffset>> = get(row, column)?;
    Ok(value.map(|value| value.with_timezone(&Utc)))
}

/// Converts a stored `INTEGER` id to the DTO's `i64`.
pub(crate) fn id(value: i32) -> i64 {
    i64::from(value)
}

/// Runs a statement and reads every row.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn rows(
    db: &impl ConnectionTrait,
    sql: impl Into<String>,
    values: Vec<Value>,
) -> Result<Vec<QueryResult>, DbError> {
    Ok(db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await?)
}

/// Runs a statement and reads its first row, when it has one.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn one(
    db: &impl ConnectionTrait,
    sql: impl Into<String>,
    values: Vec<Value>,
) -> Result<Option<QueryResult>, DbError> {
    Ok(db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await?)
}

/// Runs a statement that always answers one row, such as an aggregate.
///
/// `what` names the query in the error a statement that answered nothing gives.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails or answers no row.
pub async fn required_one(
    db: &impl ConnectionTrait,
    sql: impl Into<String>,
    values: Vec<Value>,
    what: &str,
) -> Result<QueryResult, DbError> {
    one(db, sql, values).await?.ok_or_else(|| {
        DbError::Database(DbErr::RecordNotFound(format!(
            "the {what} query returned no row"
        )))
    })
}

/// `ids` as one `BIGINT[]` bind, for a statement that takes a batch of ids.
#[must_use]
pub fn bigint_array(ids: &[i64]) -> Value {
    Value::Array(
        sea_orm::sea_query::ArrayType::BigInt,
        Some(Box::new(ids.iter().copied().map(Value::from).collect())),
    )
}

/// `names` as one `TEXT[]` bind, for a statement that scopes by Repo names.
#[must_use]
pub fn text_array(names: &[String]) -> Value {
    Value::Array(
        sea_orm::sea_query::ArrayType::String,
        Some(Box::new(names.iter().cloned().map(Value::from).collect())),
    )
}

/// Reads a stored JSON array of Repo names.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] when the value is not an array of
/// strings.
pub(crate) fn repos_from_json(value: &JsonValue) -> Result<Vec<String>, DbError> {
    let JsonValue::Array(items) = value else {
        return Err(DbError::UnusableStoredValue {
            column: "repos",
            what: "a JSON array of Repo names",
            detail: format!("got {value}"),
        });
    };
    let mut repos = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item.as_str() else {
            return Err(DbError::UnusableStoredValue {
                column: "repos",
                what: "a JSON array of Repo names",
                detail: format!("got {item}"),
            });
        };
        repos.push(name.to_owned());
    }
    Ok(repos)
}

/// Reads stored provider groups, where `None` means unknown.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] when the value is not an array of
/// strings.
pub(crate) fn groups_from_json(value: Option<JsonValue>) -> Result<Groups, DbError> {
    match value {
        None | Some(JsonValue::Null) => Ok(Groups::Unknown),
        Some(JsonValue::Array(items)) => {
            let mut groups = Vec::with_capacity(items.len());
            for item in items {
                let Some(name) = item.as_str() else {
                    return Err(DbError::UnusableStoredValue {
                        column: "groups",
                        what: "a JSON array of strings",
                        detail: format!("got {item}"),
                    });
                };
                groups.push(name.to_owned());
            }
            Ok(Groups::Known(groups))
        }
        Some(other) => Err(DbError::UnusableStoredValue {
            column: "groups",
            what: "a JSON array of strings",
            detail: format!("got {other}"),
        }),
    }
}

/// The `$n` placeholders from `start`, one per bind: `$3, $4, $5`.
#[must_use]
pub fn placeholder_list(start: usize, count: usize) -> String {
    (start..start + count)
        .map(|n| format!("${n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The placeholder list of one `VALUES` row: `($3, $4, $5)` for a start of 3.
#[must_use]
pub fn value_row(start: usize, width: usize) -> String {
    format!("({})", placeholder_list(start, width))
}

/// Moves every placeholder in `sql` up by `offset`, saturating: an offset of 4
/// turns `$1` into `$5`.
///
/// A run saturates because of the value it spells, never because of its length:
/// leading zeroes are read as the number they pad, so a padded `$0001` is
/// placeholder 1 and moves to `$5` like any other. A run spells no placeholder
/// when its value is past the largest `usize`, and only then does it answer that
/// largest number.
///
/// The move is exact because no statement in this crate dollar-quotes a body
/// or spells a placeholder inside a single-quoted SQL string, where a dollar
/// sign is only literal text; the SQL test file of this crate holds every
/// source file to that rule. A dollar sign that no ASCII digit follows is
/// copied unchanged, so a tag opening a quoted body never moves.
#[must_use]
pub fn renumber(sql: &str, offset: usize) -> String {
    let mut moved = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '$' {
            moved.push(ch);
            continue;
        }
        let mut digits = String::new();
        while let Some(&digit) = chars.peek() {
            if !digit.is_ascii_digit() {
                break;
            }
            digits.push(digit);
            chars.next();
        }
        moved.push('$');
        if digits.is_empty() {
            continue;
        }
        // The limit is the value the digits spell, not the length of the run:
        // leading zeroes are read as the number they pad. A run spelling what
        // no placeholder holds saturates rather than overflowing in a debug
        // build.
        let number = digits.parse::<usize>().unwrap_or(usize::MAX);
        moved.push_str(&number.saturating_add(offset).to_string());
    }
    moved
}

/// A piece of a statement, the placeholders its text has spent, and the values
/// they name.
///
/// A fragment built through [`Fragment::new`] and [`Fragment::bind`] spends the
/// numbers it holds, so its text starts at `$1`, and so does the one
/// [`Binds::into_fragment`] answers from a builder. [`Fragment::embed`] and
/// [`Binds::embed`] move an embedded fragment past what the outer has spent, so
/// neither side counts placeholders.
#[derive(Debug, Clone, Default)]
pub struct Fragment {
    sql: String,
    values: Vec<Value>,
    /// The placeholders this text has spent: the offset an embed gives the inner
    /// fragment, and the highest number this text can name.
    spent: usize,
}

impl Fragment {
    /// A fragment of `sql`, whose own placeholders start at `$1`.
    #[must_use]
    pub fn new(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            values: Vec::new(),
            spent: 0,
        }
    }

    /// Binds `value` and answers the placeholder that names it: `$1` first, and
    /// after every number this fragment has already spent.
    pub fn bind(&mut self, value: Value) -> String {
        let placeholder = format!("${}", self.spent.saturating_add(1));
        self.values.push(value);
        self.spent = self.spent.saturating_add(1);
        placeholder
    }

    /// The text of the fragment, in the fragment's own numbering.
    #[must_use]
    pub fn sql(&self) -> &str {
        &self.sql
    }

    /// The values bound so far, in bind order.
    #[must_use]
    pub fn values(&self) -> &[Value] {
        &self.values
    }

    /// The text and the bound values, in bind order.
    ///
    /// This is how a fragment joins a statement outside [`Fragment::embed`] or
    /// [`Binds::embed`]: the text keeps its own numbering, so the caller moves it
    /// with [`renumber`] and puts these values after the ones that statement
    /// already holds.
    #[must_use]
    pub fn into_parts(self) -> (String, Vec<Value>) {
        (self.sql, self.values)
    }

    /// Refuses a fragment whose text spent a number it holds no value for, in
    /// every build profile.
    ///
    /// Such a fragment came from a builder that spent placeholders it never
    /// bound, so its text agrees only with the numbering of the statement that
    /// built it. [`renumber`] moves numbers up only, so embedding it elsewhere
    /// would answer a number that names no value: the fragment joins that
    /// statement instead, through [`Fragment::sql`] and [`Fragment::into_parts`].
    ///
    /// The refusal is an assertion rather than a debug-only one because an
    /// unrefused embed answers text: a release build would hand that text and its
    /// short bind list to PostgreSQL, where the mismatch is a query error at best
    /// and a wrong answer at worst. A caller that hits it wrote a program bug, so
    /// there is nothing to recover from.
    ///
    /// # Panics
    ///
    /// Always, when the two counts differ. The message names both of them, and
    /// `#[track_caller]` reports the embed that asked for the fragment.
    #[track_caller]
    fn assert_renumerable(&self) {
        assert!(
            self.spent == self.values.len(),
            "a fragment that reserves numbers joins only the statement that reserved them: {} \
             spent, {} held",
            self.spent,
            self.values.len(),
        );
    }

    /// Appends the values of `inner` and answers its text, moved past the
    /// placeholders this fragment has spent.
    ///
    /// The offset counts the placeholders this fragment has spent, so an embedded
    /// fragment never collides with a number this one named; for a fragment whose
    /// every spent number has a value, that is the number of values it holds.
    ///
    /// # Panics
    ///
    /// When `inner` spent a number it holds no value for, in every build profile:
    /// such a fragment agrees only with the numbering of the statement that built
    /// it, and no renumbering can place it here. The message of the refusal names
    /// the two counts.
    #[track_caller]
    pub fn embed(&mut self, inner: Self) -> String {
        inner.assert_renumerable();
        let inner_spent = inner.spent;
        let (sql, values) = inner.into_parts();
        let sql = renumber(&sql, self.spent);
        self.values.extend(values);
        self.spent = self.spent.saturating_add(inner_spent);
        sql
    }
}

/// The conditions of one statement, with the binds they need.
///
/// The first bind takes `$1`. A nested piece of SQL arrives as a [`Fragment`],
/// whose numbering [`Binds::embed`] moves, so no caller counts the placeholders of
/// the piece it embeds.
#[derive(Debug, Clone)]
pub struct Binds {
    conditions: Vec<String>,
    values: Vec<Value>,
    next: usize,
}

impl Default for Binds {
    fn default() -> Self {
        Self::new()
    }
}

impl Binds {
    /// A builder whose first placeholder is `$1`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            conditions: Vec::new(),
            values: Vec::new(),
            next: 1,
        }
    }

    /// The placeholder the next bind takes, without binding a value.
    #[must_use]
    pub fn next(&self) -> String {
        format!("${}", self.next)
    }

    /// Binds `value` and answers the placeholder that names it.
    pub fn bind(&mut self, value: Value) -> String {
        let placeholder = self.next();
        self.values.push(value);
        self.next += 1;
        placeholder
    }

    /// Adds `column = $n` and binds the value.
    pub fn eq(&mut self, column: &str, value: Value) {
        let placeholder = self.bind(value);
        self.raw(format!("{column} = {placeholder}"));
    }

    /// Adds a condition with no bind of its own.
    pub fn raw(&mut self, condition: impl Into<String>) {
        self.conditions.push(condition.into());
    }

    /// Appends the values of `fragment` and answers its text, moved to the
    /// numbering of this builder.
    ///
    /// The offset counts the placeholders this builder has spent, so an embedded
    /// fragment never collides with a number this builder named. The rule reads the
    /// same for a fragment: it may name the numbers it spent, and its values are
    /// the last of them, so a fragment that spent more numbers than it holds names
    /// values no bind list has.
    ///
    /// # Panics
    ///
    /// When `fragment` spent a number it holds no value for, in every build
    /// profile: embedding it would answer numbers that name no bound value, so the
    /// embed refuses it instead. The message names the two counts.
    #[must_use]
    #[track_caller]
    pub fn embed(&mut self, fragment: Fragment) -> String {
        fragment.assert_renumerable();
        let spent = fragment.spent;
        let (sql, values) = fragment.into_parts();
        let sql = renumber(&sql, self.next.saturating_sub(1));
        self.next += spent;
        self.values.extend(values);
        sql
    }

    /// Adds the renumbered text of `fragment` as a condition, with its values.
    ///
    /// # Panics
    ///
    /// When `fragment` spent a number it holds no value for, in every build
    /// profile: nothing is added to the builder in that case. See
    /// [`Binds::embed`], which this method goes through.
    #[track_caller]
    pub fn condition(&mut self, fragment: Fragment) {
        let condition = self.embed(fragment);
        self.raw(condition);
    }

    /// The builder as a [`Fragment`], holding its own ` WHERE ...` suffix.
    ///
    /// The fragment has spent every number the builder spent and holds the value
    /// each of them names, so suffix and values answer one numbering, and an embed
    /// into this fragment continues after it.
    #[must_use]
    pub fn into_fragment(self) -> Fragment {
        let sql = self.suffix();
        Fragment {
            sql,
            values: self.values,
            spent: self.next.saturating_sub(1),
        }
    }

    /// The values bound so far, in bind order.
    #[must_use]
    pub fn values(&self) -> &[Value] {
        &self.values
    }

    /// The bound values, in bind order.
    #[must_use]
    pub fn into_values(self) -> Vec<Value> {
        self.values
    }

    /// The ` WHERE ...` suffix, or nothing when no condition was added.
    #[must_use]
    pub fn suffix(&self) -> String {
        if self.conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", self.conditions.join(" AND "))
        }
    }
}

#[cfg(test)]
mod tests {
    //! The embed guard, which needs the private counts: a fragment that spent a number it
    //! holds no value for is unbuildable through the public API, so only this module can
    //! hand one to an embed. Each refusal is caught rather than unwound, so a test reads
    //! the two counts the guard compared and the call `#[track_caller]` blamed for them.

    use std::panic;
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};

    use super::*;

    /// What a refusal reported: the counts it compared, and the source position
    /// `#[track_caller]` gave the call that asked for the fragment.
    #[derive(Clone)]
    struct Refusal {
        message: String,
        file: String,
        line: u32,
    }

    /// The panic hook belongs to the whole process, so one refusal is caught at a time
    /// even when the harness runs these tests on several threads.
    static CAUGHT: Mutex<()> = Mutex::new(());

    /// A fragment whose text spent `$1` through `$3` and holds one value: the shape the
    /// guard refuses, because two of its numbers name no value.
    fn spent_more_than_it_holds() -> Fragment {
        Fragment {
            sql: " WHERE x = $3".to_owned(),
            values: vec![Value::from(1_i64)],
            spent: 3,
        }
    }

    /// A fragment whose text spent nothing and holds the value its own `$1` names: the
    /// same disagreement read the other way, which the guard compares just as strictly.
    fn holds_without_spending() -> Fragment {
        Fragment {
            sql: " WHERE x = $1".to_owned(),
            values: vec![Value::from(1_i64)],
            spent: 0,
        }
    }

    /// A fragment that spent one number and holds the value it names: the outer side of
    /// the embed of a statement that bound its first placeholder.
    fn spent_one_number() -> Fragment {
        let mut outer = Fragment::new("a = $1");
        outer.bind(Value::from(9_i64));
        outer
    }

    /// Runs `refuses` with the panic hook replaced, and answers what the refusal it raised
    /// reported: the message and the position it blamed. The default hook is restored
    /// before this answers, so a call that answered fails the test that asked for it.
    fn refusal<T>(refuses: impl FnOnce() -> T + panic::UnwindSafe) -> Refusal {
        let reported = Arc::new(OnceLock::new());
        let recorded = Arc::clone(&reported);
        let _one_at_a_time = CAUGHT.lock().unwrap_or_else(PoisonError::into_inner);
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let message = info
                .payload()
                .downcast_ref::<String>()
                .cloned()
                .unwrap_or_default();
            let _ = recorded.set(info.location().map(|site| Refusal {
                message,
                file: site.file().to_owned(),
                line: site.line(),
            }));
        }));
        let _ = panic::catch_unwind(refuses);
        panic::set_hook(previous);
        reported
            .get()
            .cloned()
            .flatten()
            .expect("the refusal ran the hook, which recorded what it blamed the call for")
    }

    #[test]
    fn a_builder_refuses_a_fragment_that_belongs_to_another_statement() {
        let refused = refusal(|| Binds::new().embed(spent_more_than_it_holds()));
        assert!(
            refused.message.contains("3 spent, 1 held"),
            "the refusal compared other counts: {}",
            refused.message
        );
    }

    #[test]
    fn a_fragment_refuses_a_fragment_that_belongs_to_another_statement() {
        let refused = refusal(|| spent_one_number().embed(spent_more_than_it_holds()));
        assert!(
            refused.message.contains("3 spent, 1 held"),
            "the refusal compared other counts: {}",
            refused.message
        );
    }

    #[test]
    fn a_builder_refuses_a_fragment_holding_more_values_than_it_spent() {
        let refused = refusal(|| Binds::new().embed(holds_without_spending()));
        assert!(
            refused.message.contains("0 spent, 1 held"),
            "the guard compares the two counts, so a fragment short the other way is refused \
             too: {}",
            refused.message
        );
    }

    #[test]
    fn repos_from_json_refuses_a_non_array_and_a_non_string_entry() {
        let not_array = serde_json::json!({"acme/x": true});
        let refused = repos_from_json(&not_array).expect_err("a non-array is refused");
        assert!(
            matches!(
                refused,
                DbError::UnusableStoredValue {
                    column: "repos",
                    ..
                }
            ),
            "{refused:?}"
        );
        let bad_entry = serde_json::json!(["acme/x", 7]);
        let refused = repos_from_json(&bad_entry).expect_err("a non-string is refused");
        assert!(
            matches!(
                refused,
                DbError::UnusableStoredValue {
                    column: "repos",
                    ..
                }
            ),
            "{refused:?}"
        );
        assert_eq!(
            repos_from_json(&serde_json::json!(["acme/x"])).expect("a valid Repo array"),
            vec!["acme/x".to_owned()]
        );
    }

    #[test]
    fn a_refused_condition_is_reported_at_the_call_that_asked_for_it() {
        let call = line!();
        let refused = refusal(|| Binds::new().condition(spent_more_than_it_holds()));
        assert!(
            refused.message.contains("3 spent, 1 held"),
            "the refusal compared other counts: {}",
            refused.message
        );
        assert_eq!(
            refused.file,
            file!(),
            "a refusal that named another file came from inside the guard, not from the embed"
        );
        assert!(
            (call..line!()).contains(&refused.line),
            "the refusal named line {}, which is not the `condition` call of this test",
            refused.line
        );
    }
}
