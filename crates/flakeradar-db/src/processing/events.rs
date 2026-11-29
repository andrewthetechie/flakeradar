//! The Tier-change events a rescore sends: the per-entity `Notices` descriptor,
//! and the read that names the rows an event reports.
//!
//! Scoring lives in the rescore and whether a move is worth a Notification lives
//! in the core decision (ADR 0009); this only names the rows and builds the
//! events, so the three can change without disturbing each other.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use flakeradar_core::helpers::tier_for;
use flakeradar_core::model::EntityKind;
use flakeradar_core::notify::TierChange;
use sea_orm::{ConnectionTrait, QueryResult, Value};

use crate::batching::chunks;
use crate::error::DbError;
use crate::sql::{Fragment, get, placeholder_list, rows};

use super::rescore::{Planned, Update};

/// The `Notices` that report `kind`'s Tier changes.
pub(super) fn notices_of(kind: EntityKind) -> &'static Notices {
    match kind {
        EntityKind::Test => &TEST_NOTICES,
        EntityKind::Job => &JOB_NOTICES,
    }
}

/// What differs between a Test's and a Job's Tier change.
pub(super) struct Notices {
    /// The statement naming the rows an event reports, which writes its own
    /// `IN` list and binds the ids it names.
    names_sql: fn(&[i32]) -> Fragment,
    /// Builds the event from one row's name columns.
    change: fn(&Update, &QueryResult) -> Result<TierChange, DbError>,
}

/// The Tests' Tier changes.
const TEST_NOTICES: Notices = Notices {
    names_sql: test_names_sql,
    change: test_change,
};

/// The Jobs' Tier changes.
const JOB_NOTICES: Notices = Notices {
    names_sql: job_names_sql,
    change: job_change,
};

/// The statement naming the Tests an event reports: it writes the `IN` list for
/// `ids` and binds them in slice order, so the numbering belongs to this file.
fn test_names_sql(ids: &[i32]) -> Fragment {
    let mut fragment = Fragment::new(format!(
        "SELECT t.id, t.classname, t.name, p.name AS project, r.name AS repo \
           FROM test_cases t \
           JOIN projects p ON p.id = t.project_id \
           JOIN repos r ON r.id = p.repo_id \
          WHERE t.id IN ({}) ORDER BY t.id",
        placeholder_list(1, ids.len())
    ));
    for id in ids {
        fragment.bind(Value::from(*id));
    }
    fragment
}

/// The statement naming the Jobs an event reports, with the same rule for `ids`.
fn job_names_sql(ids: &[i32]) -> Fragment {
    let mut fragment = Fragment::new(format!(
        "SELECT j.id, j.name, p.name AS pipeline, r.name AS repo \
           FROM jobs j \
           JOIN pipelines p ON p.id = j.pipeline_id \
           JOIN repos r ON r.id = p.repo_id \
          WHERE j.id IN ({}) ORDER BY j.id",
        placeholder_list(1, ids.len())
    ));
    for id in ids {
        fragment.bind(Value::from(*id));
    }
    fragment
}

/// The Tier change a Test's row names.
fn test_change(update: &Update, row: &QueryResult) -> Result<TierChange, DbError> {
    Ok(TierChange {
        kind: EntityKind::Test,
        id: i64::from(update.id),
        repo: get(row, "repo")?,
        project: Some(get(row, "project")?),
        name: get(row, "name")?,
        flakiness_score: update.flakiness_score,
        tier: tier_for(update.flakiness_score, update.flaky_since.is_some()),
        proven_flake_count: usize::try_from(update.confirmed_flake_count).unwrap_or(0),
        classname: Some(get(row, "classname")?),
        pipeline: None,
        failure_category: update.failure_category,
        broken: false,
    })
}

/// The Tier change a Job's row names.
fn job_change(update: &Update, row: &QueryResult) -> Result<TierChange, DbError> {
    Ok(TierChange {
        kind: EntityKind::Job,
        id: i64::from(update.id),
        repo: get(row, "repo")?,
        project: None,
        name: get(row, "name")?,
        flakiness_score: update.flakiness_score,
        tier: tier_for(update.flakiness_score, update.flaky_since.is_some()),
        proven_flake_count: usize::try_from(update.confirmed_flake_count).unwrap_or(0),
        classname: None,
        pipeline: Some(get(row, "pipeline")?),
        failure_category: None,
        broken: false,
    })
}

/// Notifications for the rows whose flaky state this rescore moves (ADR 0009).
///
/// The decision has already said which rows send what, so this only names them:
/// the id order and the read of the names are the same for both entities, and
/// the descriptor carries what differs in the event itself.
pub(super) async fn tier_changes(
    db: &impl ConnectionTrait,
    notices: &Notices,
    planned: &[Planned],
) -> Result<Vec<TierChange>, DbError> {
    // The named rows are read back into a map keyed by id, so the events go out
    // in id order whatever order the caller listed the ids in, and a tier
    // crossing comes before the broken change of the same id.
    let by_id: BTreeMap<i32, &Planned> =
        planned.iter().map(|plan| (plan.update.id, plan)).collect();
    if by_id.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i32> = by_id.keys().copied().collect();
    let mut named: BTreeMap<i32, Vec<TierChange>> = BTreeMap::new();
    for chunk in chunks(&ids) {
        let (sql, values) = (notices.names_sql)(chunk).into_parts();
        for row in rows(db, sql, values).await? {
            let id: i32 = get(&row, "id")?;
            let Some(plan) = by_id.get(&id) else {
                continue;
            };
            // Both changes of one id are built from the same row: the crossing,
            // then the broken change that sets the flag on it.
            let mut changes = Vec::new();
            if plan.crossing {
                changes.push((notices.change)(&plan.update, &row)?);
            }
            if plan.broken_change {
                let mut change = (notices.change)(&plan.update, &row)?;
                change.broken = true;
                changes.push(change);
            }
            named.insert(id, changes);
        }
    }
    // A row deleted before this read names nothing, so it sends nothing.
    Ok(ids
        .iter()
        .filter_map(|id| named.get(id))
        .flatten()
        .cloned()
        .collect())
}

#[cfg(test)]
mod tests {
    //! The two statements name their own ids: the `$n` run in the text and the
    //! bind list are the same ids counted once (ADR 0014), so the agreement of
    //! the two is checked rather than reasoned about.

    use sea_orm::Value;

    use super::{job_names_sql, test_names_sql};
    use crate::batching::CHUNK;

    /// The numbers the `IN` list of a fragment's text spells, in order.
    fn spelled(sql: &str) -> Vec<usize> {
        sql.split('$')
            .skip(1)
            .map(|run| {
                let digits: String = run.chars().take_while(char::is_ascii_digit).collect();
                digits
                    .parse::<usize>()
                    .expect("a placeholder spells a number")
            })
            .collect()
    }

    /// The Tests' statement, with the ids named as the caller listed them: `$1`
    /// is the first id of the slice, whatever its value.
    #[test]
    fn the_tests_statement_lists_its_ids_and_binds_the_same_ones() {
        let fragment = test_names_sql(&[7, 3]);
        assert_eq!(
            fragment.sql(),
            "SELECT t.id, t.classname, t.name, p.name AS project, r.name AS repo \
               FROM test_cases t \
               JOIN projects p ON p.id = t.project_id \
               JOIN repos r ON r.id = p.repo_id \
               WHERE t.id IN ($1, $2) ORDER BY t.id"
        );
        assert_eq!(
            fragment.values(),
            [Value::from(7_i32), Value::from(3_i32)].as_slice()
        );
    }

    /// The Jobs' statement carries the same numbering over its own joins.
    #[test]
    fn the_jobs_statement_lists_its_ids_and_binds_the_same_ones() {
        let fragment = job_names_sql(&[7, 3]);
        assert_eq!(
            fragment.sql(),
            "SELECT j.id, j.name, p.name AS pipeline, r.name AS repo \
               FROM jobs j \
               JOIN pipelines p ON p.id = j.pipeline_id \
               JOIN repos r ON r.id = p.repo_id \
               WHERE j.id IN ($1, $2) ORDER BY j.id"
        );
        assert_eq!(
            fragment.values(),
            [Value::from(7_i32), Value::from(3_i32)].as_slice()
        );
    }

    /// One full chunk is a statement of its own, so its text spells `$1` to
    /// `$1000` in order and holds one bind per id, in the order listed.
    #[test]
    fn a_full_chunk_spells_every_number_it_binds() {
        // Ascending ids would pass with a bind list sorted by the builder, so
        // the slice is descending: the order the caller listed is the order bound.
        let chunk = i32::try_from(CHUNK).expect("a chunk fits an i32");
        let ids: Vec<i32> = (0..chunk).map(|n| chunk - n).collect();
        for fragment in [test_names_sql(&ids), job_names_sql(&ids)] {
            let numbers = spelled(fragment.sql());
            assert_eq!(numbers.len(), ids.len(), "one number per id");
            assert!(
                numbers.iter().copied().eq(1..=ids.len()),
                "the run should be $1 to ${}, not {:?} to {:?}",
                ids.len(),
                numbers.first(),
                numbers.last()
            );
            assert_eq!(
                fragment.values(),
                ids.iter()
                    .map(|id| Value::from(*id))
                    .collect::<Vec<_>>()
                    .as_slice(),
                "the binds follow the slice"
            );
        }
    }

    /// The empty slice is the one text `placeholder_list` answers with no
    /// numbers, and it binds nothing: `tier_changes` never sends it.
    #[test]
    fn no_ids_spells_no_numbers_and_binds_nothing() {
        for fragment in [test_names_sql(&[]), job_names_sql(&[])] {
            assert!(spelled(fragment.sql()).is_empty(), "{}", fragment.sql());
            assert!(
                fragment.values().is_empty(),
                "a statement that names no ids binds nothing"
            );
        }
        assert!(
            test_names_sql(&[])
                .sql()
                .contains("WHERE t.id IN () ORDER BY t.id")
        );
    }
}
