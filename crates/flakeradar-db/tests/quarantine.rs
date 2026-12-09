//! Quarantine: the decision a request body describes, and what the shared write
//! and the shared lapse path store for it against a real database.
//!
//! The clock is injected, so the expiry the write computes is a value the test
//! states rather than one it waits for. The lapse test and the refusal test pin
//! what the HTTP suite and the prune tests can only agree on: a quarantine whose
//! expiry has passed leaves exactly the state the clearing [`Decision`] leaves,
//! and a quarantine named for a Job is a pairing no descriptor states, so it is
//! refused with nothing written.
//!
//! The write's error contract is pinned from below, where the HTTP suite cannot
//! reach: a statement the database refuses is a [`DbError::Database`] and stores
//! nothing, a read the database refuses is an error rather than a row that is
//! gone, and a row the answer cannot map is reported rather than served.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a fixture or a read does not behave"
)]

use std::sync::Arc;

use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use flakeradar_core::{
    dto::{QuarantineIn, TestOut},
    model::EntityKind,
};
use flakeradar_db::{
    DbError,
    decision::{Decision, DecisionKind, DecisionOut, clear_expired, decision, set_decision},
    entities::{jobs, test_cases},
    reads::ReadSettings,
};
use flakeradar_test_support::{
    FixedClock, TestDb, make_job, make_pipeline, make_project, make_test_case,
};
use sea_orm::{ConnectionTrait as _, EntityTrait as _};

/// The Test the shared write answered: a Test row answers no other shape.
fn stored_test(answer: DecisionOut) -> TestOut {
    let DecisionOut::Test(test) = answer else {
        panic!("a Test write answers the Test shape, got {answer:?}");
    };
    test
}

/// The body of a quarantine request, with the reason and expiry the person gave.
fn body(reason: Option<&str>, expires_in_days: Option<i64>) -> QuarantineIn {
    QuarantineIn {
        quarantined: true,
        reason: reason.map(str::to_owned),
        expires_in_days,
    }
}

/// A fixed instant, so the expiry the write computes from the clock is a value
/// the test states.
fn at() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-10-20T09:00:00+00:00").expect("a fixed instant")
}

/// The read settings a test uses: defaults, on a stopped clock.
fn settings() -> ReadSettings {
    ReadSettings {
        clock: Arc::new(FixedClock::new(at())),
        ..ReadSettings::default()
    }
}

/// The shared write, for a Test: the decision a quarantine route hands it.
async fn write(db: &TestDb, test_id: i32, decision: Decision) -> DecisionOut {
    set_decision(
        db.connection(),
        EntityKind::Test,
        i64::from(test_id),
        decision,
        &settings(),
    )
    .await
    .expect("the write")
    .expect("the Test exists")
}

/// The same write where only the storing is the point: the clearing decision of
/// the lapse-rule test answers a row the test then reads back.
async fn write_and_drop(db: &TestDb, test_id: i32, decision: Decision) {
    let _ignored = write(db, test_id, decision).await;
}

#[test]
fn a_quarantined_body_becomes_its_quarantine() {
    assert_eq!(
        decision(body(Some("flaky on arm runners"), Some(3))),
        Decision::SetQuarantine {
            reason: Some("flaky on arm runners".to_owned()),
            expires_in_days: Some(3),
        }
    );
}

#[test]
fn a_quarantined_body_without_a_reason_or_expiry_quarantines_with_none() {
    assert_eq!(
        decision(body(None, None)),
        Decision::SetQuarantine {
            reason: None,
            expires_in_days: None,
        }
    );
}

#[test]
fn an_unquarantined_body_releases_even_with_a_reason_and_expiry() {
    let released = QuarantineIn {
        quarantined: false,
        ..body(Some("stale"), Some(9))
    };
    assert_eq!(
        decision(released),
        Decision::Clear {
            kind: DecisionKind::Quarantine
        }
    );
}

#[tokio::test]
async fn the_write_computes_the_expiry_from_the_injected_clock() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;

    let stored = stored_test(
        write(
            &db,
            test.id,
            decision(body(Some("flaky on arm runners"), Some(3))),
        )
        .await,
    );

    assert!(stored.quarantined);
    assert_eq!(
        stored.quarantine_reason.as_deref(),
        Some("flaky on arm runners")
    );
    assert_eq!(stored.quarantined_at, Some(at().with_timezone(&Utc)));
    assert_eq!(
        stored.quarantine_expires_at,
        Some((at() + TimeDelta::days(3)).with_timezone(&Utc))
    );

    let stored = test_cases::Entity::find_by_id(test.id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    assert!(stored.quarantined);
    assert_eq!(stored.quarantined_at, Some(at()));
    assert_eq!(
        stored.quarantine_reason.as_deref(),
        Some("flaky on arm runners")
    );
    assert_eq!(
        stored.quarantine_expires_at,
        Some(at() + TimeDelta::days(3))
    );
}

/// A reason with no expiry: the write stores four values, so this pins that each
/// one lands in the column the deleted statement named — the reason in the reason
/// column, the instant the decision was made in `quarantined_at`, and `NULL` in
/// the expiry the body left out.
#[tokio::test]
async fn a_quarantine_without_an_expiry_stores_the_other_three_values() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;

    let stored =
        stored_test(write(&db, test.id, decision(body(Some("flaky on windows"), None))).await);
    assert!(stored.quarantined);
    assert_eq!(stored.quarantined_at, Some(at().with_timezone(&Utc)));
    assert_eq!(
        stored.quarantine_reason.as_deref(),
        Some("flaky on windows")
    );
    assert_eq!(stored.quarantine_expires_at, None);

    let stored = test_cases::Entity::find_by_id(test.id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    assert!(stored.quarantined);
    assert_eq!(stored.quarantined_at, Some(at()));
    assert_eq!(
        stored.quarantine_reason.as_deref(),
        Some("flaky on windows")
    );
    assert_eq!(stored.quarantine_expires_at, None);
}

#[tokio::test]
async fn a_set_decision_without_values_clears_the_stored_ones() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;

    write_and_drop(
        &db,
        test.id,
        decision(body(Some("flaky on arm runners"), Some(3))),
    )
    .await;
    let stored = stored_test(
        write(
            &db,
            test.id,
            Decision::SetQuarantine {
                reason: None,
                expires_in_days: None,
            },
        )
        .await,
    );

    assert!(stored.quarantined);
    assert_eq!(stored.quarantined_at, Some(at().with_timezone(&Utc)));
    assert_eq!(stored.quarantine_reason, None);
    assert_eq!(stored.quarantine_expires_at, None);

    let stored = test_cases::Entity::find_by_id(test.id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    assert!(stored.quarantined);
    assert_eq!(stored.quarantined_at, Some(at()));
    assert_eq!(stored.quarantine_reason, None);
    assert_eq!(stored.quarantine_expires_at, None);
}

#[tokio::test]
async fn an_expired_quarantine_leaves_exactly_what_a_release_leaves() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let released = make_test_case(&project)
        .name("test_released")
        .create(&db)
        .await;
    let lapsed = make_test_case(&project)
        .name("test_lapsed")
        .create(&db)
        .await;
    let quarantine = decision(body(Some("flaky on arm runners"), Some(3)));

    write_and_drop(&db, released.id, quarantine.clone()).await;
    write_and_drop(
        &db,
        released.id,
        Decision::Clear {
            kind: DecisionKind::Quarantine,
        },
    )
    .await;
    write_and_drop(&db, lapsed.id, quarantine).await;

    let cleared = clear_expired(
        db.connection(),
        DecisionKind::Quarantine,
        at() + TimeDelta::days(10),
    )
    .await
    .expect("the lapse rule runs");

    // The lapse answers the shared named row, not a tuple: the entity it cleared,
    // which for a quarantine is always the Test, beside the id and name.
    let named: Vec<(EntityKind, i32, &str)> = cleared
        .iter()
        .map(|row| (row.entity, row.id, row.name.as_str()))
        .collect();
    assert_eq!(
        named,
        vec![(EntityKind::Test, lapsed.id, "test_lapsed")],
        "the lapse names the Test it cleared: {cleared:?}"
    );
    let after_release = test_cases::Entity::find_by_id(released.id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    let after_lapse = test_cases::Entity::find_by_id(lapsed.id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    assert!(!after_release.quarantined);
    assert!(!after_lapse.quarantined);
    assert_eq!(after_lapse.quarantined_at, after_release.quarantined_at);
    assert_eq!(
        after_lapse.quarantine_reason,
        after_release.quarantine_reason
    );
    assert_eq!(
        after_lapse.quarantine_expires_at,
        after_release.quarantine_expires_at
    );
    assert_eq!(after_release.quarantined_at, None);
    assert_eq!(after_release.quarantine_reason, None);
    assert_eq!(after_release.quarantine_expires_at, None);
}

/// Makes every `test_cases` update fail, so it is the write's own statement the
/// database refuses rather than any read of it.
async fn refuse_test_case_updates(db: &TestDb) {
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_update() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'this table is update-blocked for this test'; END $$",
        )
        .await
        .expect("the trigger function");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER refuse_test_case_update BEFORE UPDATE ON test_cases \
             FOR EACH ROW EXECUTE FUNCTION refuse_update()",
        )
        .await
        .expect("the trigger");
}

/// The one write reports a statement the database refuses as a database error,
/// and stores nothing: the Test keeps every column it had. The trigger stands in
/// for the database that refuses an `UPDATE`.
#[tokio::test]
async fn a_refused_update_surfaces_as_a_database_error() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;
    refuse_test_case_updates(&db).await;

    let refused = set_decision(
        db.connection(),
        EntityKind::Test,
        i64::from(test.id),
        decision(body(Some("flaky on arm runners"), Some(3))),
        &settings(),
    )
    .await
    .expect_err("the trigger refuses the write's statement");

    assert!(
        matches!(refused, DbError::Database(_)),
        "a refused statement is a database error, got {refused:?}"
    );

    let stored = test_cases::Entity::find_by_id(test.id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    assert!(!stored.quarantined, "the refused write stored nothing");
    assert_eq!(stored.quarantined_at, None);
    assert_eq!(stored.quarantine_reason, None);
    assert_eq!(stored.quarantine_expires_at, None);
}

/// The one write reads before it stores, so a decision for a row that is already
/// gone answers `None`: the Test a person decided about was deleted first, and
/// there is no stored row to answer.
#[tokio::test]
async fn a_decision_for_a_deleted_test_answers_none() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;
    test_cases::Entity::delete_by_id(test.id)
        .exec(db.connection())
        .await
        .expect("the Test is deleted");

    let answer = set_decision(
        db.connection(),
        EntityKind::Test,
        i64::from(test.id),
        decision(body(Some("flaky on arm runners"), Some(3))),
        &settings(),
    )
    .await
    .expect("the write runs");

    assert!(answer.is_none(), "a gone Test answers no stored row");
}

/// Renames the table the write reads, so a read of it answers the error a
/// database without that relation answers.
async fn vanish_test_case_table(db: &TestDb) {
    db.connection()
        .execute_unprepared("ALTER TABLE test_cases RENAME TO test_cases_gone")
        .await
        .expect("the table is renamed away");
}

/// A read the database refuses is reported as a database error rather than
/// answered as a row that is gone: the write cannot tell the two apart, and
/// storing a decision for a row it could not read would be the worse answer.
#[tokio::test]
async fn a_read_the_database_refuses_surfaces_as_a_database_error() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;
    vanish_test_case_table(&db).await;

    let refused = set_decision(
        db.connection(),
        EntityKind::Test,
        i64::from(test.id),
        decision(body(Some("flaky on arm runners"), Some(3))),
        &settings(),
    )
    .await
    .expect_err("the table the read names is gone");

    assert!(
        matches!(refused, DbError::Database(_)),
        "a refused read is a database error, got {refused:?}"
    );
}

/// Stores a status this version does not write, so the row the write answers
/// cannot be mapped to the leaderboard shape.
async fn store_an_unknown_status(db: &TestDb) {
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION stamp_unknown_status() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN NEW.last_status := 'bogus'; RETURN NEW; END $$",
        )
        .await
        .expect("the trigger function");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER stamp_unknown_status BEFORE UPDATE ON test_cases \
             FOR EACH ROW EXECUTE FUNCTION stamp_unknown_status()",
        )
        .await
        .expect("the trigger");
}

/// The answer is the stored row, mapped, so a row whose status is not one this
/// version writes is reported as such: the write stored the decision, and the
/// mapping of what it stored is what fails.
#[tokio::test]
async fn a_stored_status_this_version_does_not_write_is_reported() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;
    store_an_unknown_status(&db).await;

    let refused = set_decision(
        db.connection(),
        EntityKind::Test,
        i64::from(test.id),
        decision(body(Some("flaky on arm runners"), Some(3))),
        &settings(),
    )
    .await
    .expect_err("the stored status is not one this version writes");

    assert!(
        matches!(refused, DbError::UnknownExecutionStatus { ref value } if value == "bogus"),
        "an unknown stored status is reported, got {refused:?}"
    );
}

/// Drops the tables the write's read back joins as the write's own statement
/// runs, which is how a schema change another connection committed can land
/// between the write and the read that answers it.
async fn drop_joined_tables_after_update(db: &TestDb) {
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION drop_joined_tables() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN DROP TABLE projects CASCADE; RETURN NULL; END $$",
        )
        .await
        .expect("the trigger function");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER drop_joined_tables AFTER UPDATE ON test_cases \
             FOR EACH ROW EXECUTE FUNCTION drop_joined_tables()",
        )
        .await
        .expect("the trigger");
}

/// The read that answers the write can fail while the write itself succeeded,
/// and that failure is reported as a database error rather than as a gone row.
#[tokio::test]
async fn a_read_back_the_database_refuses_surfaces_as_a_database_error() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;
    drop_joined_tables_after_update(&db).await;

    let refused = set_decision(
        db.connection(),
        EntityKind::Test,
        i64::from(test.id),
        decision(body(Some("flaky on arm runners"), Some(3))),
        &settings(),
    )
    .await
    .expect_err("the tables the read back joins are gone");

    assert!(
        matches!(refused, DbError::Database(_)),
        "a refused read back is a database error, got {refused:?}"
    );
}

/// The one write refuses a quarantine named for a Job — the pairing no
/// descriptor states — before any statement runs, so the Job keeps every column
/// it had. The routes name a Test for a quarantine, so only a caller that builds
/// the pairing itself reaches this.
#[tokio::test]
async fn a_quarantine_named_for_a_job_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let pipeline = make_pipeline().create(&db).await;
    let job = make_job(&pipeline).name("unit").create(&db).await;
    let before = jobs::Entity::find_by_id(job.id)
        .one(db.connection())
        .await
        .expect("the Job reads")
        .expect("the Job exists");

    let refused = set_decision(
        db.connection(),
        EntityKind::Job,
        i64::from(job.id),
        decision(body(Some("flaky on arm runners"), Some(3))),
        &settings(),
    )
    .await
    .expect_err("a Job states no quarantine columns");

    let DbError::DecisionWithoutColumns { entity, decision } = refused else {
        panic!("expected a no-columns refusal, got {refused:?}");
    };
    assert_eq!(entity, "jobs");
    assert_eq!(decision, "quarantine");

    let after = jobs::Entity::find_by_id(job.id)
        .one(db.connection())
        .await
        .expect("the Job reads")
        .expect("the Job exists");
    assert_eq!(
        after, before,
        "the refused write reached no column of the Job row"
    );
}
