//! The operational reads behind the readiness probe and the Prometheus scrape.
//!
//! Both answers come from the database alone, so every replica reports the same
//! numbers. The reads stay off the Execution tables and the Run tables: the queue
//! and the cached score columns are all a scrape needs, which keeps its cost
//! independent of how much history a Repo holds.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use sea_orm::sea_query::Value;
use sea_orm::{ConnectionTrait, DbBackend, Statement};

use crate::error::DbError;
use crate::sql::{get, one, required_one, rows};
use crate::tier;

// One roundtrip for the queue facts.
//
// A one-argument session advisory lock (the form the Report processor holds)
// appears in pg_locks as classid = 0, objid = key, objsubid = 1. A two-integer
// advisory lock with the same classid and objid has objsubid = 2 and is a
// different lock that does not block the processor. The probe is scoped to the
// current database because pg_locks is a cluster-wide view: the same key in
// another database of the cluster belongs to that environment's leader.
const QUEUE_SQL: &str = "
    SELECT
      EXISTS(SELECT 1 FROM pg_locks
             WHERE locktype = 'advisory' AND classid = 0 AND objid::bigint = $1
               AND objsubid = 1
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())) AS leader,
      (SELECT count(*) FROM reports WHERE status = 'pending') AS pending,
      (SELECT coalesce(extract(epoch FROM (now() - min(created_at))), 0)::double precision
         FROM reports WHERE status = 'pending') AS oldest
";

// The application name of the session that holds the processor lock in this
// database. `pg_stat_activity` hides columns of other roles' sessions, so a
// coalesce keeps an unreadable name as the empty string and the caller treats
// it as not FlakeRadar.
const LOCK_HOLDER_SQL: &str = "
    SELECT coalesce(a.application_name, '') AS application_name
      FROM pg_locks l
      JOIN pg_stat_activity a ON a.pid = l.pid
     WHERE l.locktype = 'advisory' AND l.classid = 0 AND l.objid::bigint = $1
       AND l.objsubid = 1
       AND l.granted
       AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
     LIMIT 1
";

// The tiers are the stored tier state: a row with `flaky_since` set is flaky,
// one above 0 without it is suspect, otherwise stable. The rescore stamps
// `flaky_since` from `FLAKE_THRESHOLD` and clears it at `RECOVER_THRESHOLD`, so
// these gauges count exactly the tier every API row reports; the `CASE` is the
// one [`tier::tier_case`] the filters and counts share.
fn test_tiers_sql() -> String {
    format!(
        "SELECT {}, count(*) AS count FROM test_cases GROUP BY 1",
        tier::tier_case("test_cases")
    )
}

fn job_tiers_sql() -> String {
    format!(
        "SELECT {}, count(*) AS count FROM jobs GROUP BY 1",
        tier::tier_case("jobs")
    )
}

const REPORT_STATUSES_SQL: &str = "SELECT status, count(*) AS count FROM reports GROUP BY status";

const LAST_PROCESSED_SQL: &str =
    "SELECT extract(epoch FROM max(processed_at))::double precision AS last_processed FROM reports";

/// The queue facts one roundtrip returns.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QueueFacts {
    /// Whether this database has a processor leader.
    pub leader: bool,
    /// How many Reports are pending.
    pub pending: i64,
    /// The age in seconds of the oldest pending Report, `0` when none is.
    pub oldest: f64,
}

/// Whether the database answers at all.
pub async fn reachable(db: &impl ConnectionTrait) -> bool {
    one(db, "SELECT 1".to_owned(), Vec::new()).await.is_ok()
}

/// Reads the queue facts the probe and the scrape report.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails or answers no row.
pub async fn queue_facts(db: &impl ConnectionTrait, lock_key: i64) -> Result<QueueFacts, DbError> {
    let row = required_one(db, QUEUE_SQL, vec![Value::from(lock_key)], "queue").await?;
    Ok(QueueFacts {
        leader: get(&row, "leader")?,
        pending: get(&row, "pending")?,
        oldest: get(&row, "oldest")?,
    })
}

/// The application name of the session that holds the processor lock.
///
/// Answers `None` when no session holds the lock in this database, including
/// when the holder releases it between the probe and this read.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the query fails or its answer is not text.
pub async fn processor_lock_holder(
    db: &impl ConnectionTrait,
    lock_key: i64,
) -> Result<Option<String>, DbError> {
    let statement =
        Statement::from_sql_and_values(DbBackend::Postgres, LOCK_HOLDER_SQL, [lock_key.into()]);
    let row = db.query_one_raw(statement).await?;
    row.map(|row| get(&row, "application_name")).transpose()
}

/// How many Reports hold each status.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn report_status_counts(
    db: &impl ConnectionTrait,
) -> Result<BTreeMap<String, i64>, DbError> {
    counts(db, REPORT_STATUSES_SQL, "status", None).await
}

/// How many Tests hold each tier, by their stored `flaky_since` state.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn test_tier_counts(db: &impl ConnectionTrait) -> Result<BTreeMap<String, i64>, DbError> {
    counts(db, &test_tiers_sql(), "tier", None).await
}

/// How many Jobs hold each tier, by their stored `flaky_since` state.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails.
pub async fn job_tier_counts(db: &impl ConnectionTrait) -> Result<BTreeMap<String, i64>, DbError> {
    counts(db, &job_tiers_sql(), "tier", None).await
}

/// The Unix time of the most recently processed Report still retained.
///
/// The aggregate answers one row whether or not a Report was processed, so the
/// value is `None` only while the table holds none that was.
///
/// # Errors
///
/// Returns [`DbError::Database`] when the statement fails or answers no row.
pub async fn last_processed_at(db: &impl ConnectionTrait) -> Result<Option<f64>, DbError> {
    let row = required_one(db, LAST_PROCESSED_SQL, Vec::new(), "last processed").await?;
    get(&row, "last_processed")
}

/// Runs a `GROUP BY` count query into a map keyed by its `key` column.
async fn counts(
    db: &impl ConnectionTrait,
    sql: &str,
    key: &str,
    threshold: Option<f64>,
) -> Result<BTreeMap<String, i64>, DbError> {
    let values = threshold.map(Value::from).into_iter().collect();
    let mut counts = BTreeMap::new();
    for row in rows(db, sql, values).await? {
        let group: String = get(&row, key)?;
        let count: i64 = get(&row, "count")?;
        let _ = counts.insert(group, count);
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    //! The query text needs no database.

    use super::{
        LAST_PROCESSED_SQL, LOCK_HOLDER_SQL, QUEUE_SQL, REPORT_STATUSES_SQL, job_tiers_sql,
        test_tiers_sql,
    };

    #[test]
    fn the_ops_queries_stay_off_the_execution_tables() {
        // The probe and the scrape read the queue and the cached score columns;
        // a query here that reached the Execution tables would make every scrape
        // and every readiness check as expensive as the whole history.
        for sql in [
            QUEUE_SQL.to_owned(),
            test_tiers_sql(),
            job_tiers_sql(),
            REPORT_STATUSES_SQL.to_owned(),
            LAST_PROCESSED_SQL.to_owned(),
            LOCK_HOLDER_SQL.to_owned(),
        ] {
            let lowered = sql.to_lowercase();
            for table in ["test_executions", "test_runs", "job_executions"] {
                assert!(!lowered.contains(table), "{table} in {sql}");
            }
        }
        // The capture really sees the ops queries themselves.
        assert!(QUEUE_SQL.contains("pg_locks"));
        assert!(QUEUE_SQL.contains("reports"));
        assert!(test_tiers_sql().contains("test_cases"));
        assert!(job_tiers_sql().contains("jobs"));
    }
}
