//! The one decision suite: the cases both entities share, driven through the shared
//! interface against a real database, and the conversions that feed it.
//!
//! Every case here reaches a stored row the same way a route does — through
//! [`set_decision`] for the write and [`clear_expired`] for the lapse a maintenance
//! round runs — so one test covers a Test and a Job rather than each decision
//! keeping a fixture of its own shape. The clock is injected, so the expiry the
//! write computes is a value this file states, never one it waits for.
//!
//! The cases are the four a decision can be in — set, re-set, cleared, and expired —
//! read on both sides of a maintenance round, plus the one pairing no descriptor
//! states: a quarantine named for a Job, which the write refuses before any statement
//! runs because a Job states no quarantine columns. A Quarantine is a Test decision
//! (ADR 0011, `docs/adr/0011-quarantine-gate-mode.md`, is what keeps it one stored
//! boolean per Test).
//!
//! Both decisions enter through the one conversion, so this file owns both bodies:
//! what each becomes, the day count an acknowledge body requires and refuses to
//! invent, and the one value the two bodies agree on. The same write's HTTP pins stay
//! where they are — `quarantine_toggles_and_lists_one_project` and
//! `acknowledge_sets_and_clears_one_test` in `crates/flakeradar/tests/reads.rs`, and
//! `acknowledge_sets_and_clears_one_job` in `crates/flakeradar/tests/jobs.rs` — which
//! pin the body and status on the wire rather than the stored columns.
//!
//! The write's error contract is pinned from below here, where the HTTP suite cannot
//! reach: a statement the database refuses is a [`DbError::Database`] and stores
//! nothing, a read the database refuses is an error rather than a row that is
//! gone, and a row the answer cannot map is reported rather than served.
//!
//! Each test below names the pin it is now the merged home of, from the two retired
//! fixtures, `tests/quarantine.rs` and `tests/acknowledge.rs`.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a fixture or a read does not behave"
)]

use std::sync::Arc;

use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use flakeradar_core::{
    dto::{AcknowledgeIn, JobOut, QuarantineIn, TestOut},
    model::EntityKind,
};
use flakeradar_db::{
    DbError,
    decision::{
        Decision, DecisionBody, DecisionKind, DecisionOut, ExpiredDecision, clear_expired,
        decision, set_decision,
    },
    entities::{jobs, test_cases},
    reads::ReadSettings,
};
use flakeradar_test_support::{
    FixedClock, TestDb, make_job, make_pipeline, make_project, make_test_case,
};
use sea_orm::{ConnectionTrait as _, EntityTrait as _};

/// The four columns a Test's quarantine stores, in the order the descriptor states
/// them: the flag, the instant, the reason and the expiry.
type QuarantineColumns = (
    bool,
    Option<DateTime<FixedOffset>>,
    Option<String>,
    Option<DateTime<FixedOffset>>,
);

/// The two columns an acknowledgement stores on either scored table: the expiry a
/// read compares and the reason it came with.
type AcknowledgeColumns = (Option<DateTime<FixedOffset>>, Option<String>);

/// The same pair as an answer carries it, in the instant the wire serves.
type AnsweredAcknowledge = (Option<DateTime<Utc>>, Option<String>);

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

/// The shared write, for either scored entity, answered in the row's own shape.
async fn write(db: &TestDb, kind: EntityKind, id: i32, decision: Decision) -> DecisionOut {
    set_decision(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::legacy_token(),
        None,
        kind,
        i64::from(id),
        decision,
        &settings(),
    )
    .await
    .expect("the write")
    .expect("the row exists")
}

/// The shared write where only the storing is the point: the test reads the row
/// back rather than answering the shape it stored.
async fn write_and_drop(db: &TestDb, kind: EntityKind, id: i32, decision: Decision) {
    let _ignored = write(db, kind, id, decision).await;
}

/// The Test the shared write answered: a Test row answers no other shape.
fn stored_test(answer: DecisionOut) -> TestOut {
    let DecisionOut::Test(test) = answer else {
        panic!("a Test write answers the Test shape, got {answer:?}");
    };
    test
}

/// The Job the shared write answered, in the Job's own leaderboard shape.
fn stored_job(answer: DecisionOut) -> JobOut {
    let DecisionOut::Job(job) = answer else {
        panic!("a Job write answers the Job shape, got {answer:?}");
    };
    job
}

/// The stored Test row: the row the write went to, not the shape it answered.
async fn read_test(db: &TestDb, id: i32) -> test_cases::Model {
    test_cases::Entity::find_by_id(id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists")
}

/// The stored Job row.
async fn read_job(db: &TestDb, id: i32) -> jobs::Model {
    jobs::Entity::find_by_id(id)
        .one(db.connection())
        .await
        .expect("the Job reads")
        .expect("the Job exists")
}

/// The body of a quarantine request, with the reason and expiry the person gave.
fn body(reason: Option<&str>, expires_in_days: Option<i64>) -> QuarantineIn {
    QuarantineIn {
        quarantined: true,
        reason: reason.map(str::to_owned),
        expires_in_days,
    }
}

/// A Test quarantine, with the reason and day count the person gave.
fn quarantine(reason: Option<&str>, days: Option<i64>) -> Decision {
    Decision::SetQuarantine {
        reason: reason.map(str::to_owned),
        expires_in_days: days,
    }
}

/// An acknowledgement, with the reason and day count an acknowledge body names.
fn acknowledge(reason: Option<&str>, days: i64) -> Decision {
    Decision::SetAcknowledge {
        reason: reason.map(str::to_owned),
        days,
    }
}

/// The withdrawal of one decision, whichever entity it was set on.
fn clear(kind: DecisionKind) -> Decision {
    Decision::Clear { kind }
}

/// Every decision column a Test row holds, in one value: what a lapse and a release
/// are compared on, so a test never has to name a column twice.
fn decisions_of(test: &test_cases::Model) -> (QuarantineColumns, AcknowledgeColumns) {
    (
        (
            test.quarantined,
            test.quarantined_at,
            test.quarantine_reason.clone(),
            test.quarantine_expires_at,
        ),
        (test.acknowledged_until, test.acknowledge_reason.clone()),
    )
}

/// The decision columns a Job row holds: the acknowledgement pair, and nothing
/// beside it, because a Job states no quarantine.
fn decisions_of_job(job: &jobs::Model) -> AcknowledgeColumns {
    (job.acknowledged_until, job.acknowledge_reason.clone())
}

/// The acknowledgement pair an answer carries, whichever entity the write stored it
/// on: the two shapes name the same columns, so one helper reads both.
fn answered_pair(answer: &DecisionOut) -> AnsweredAcknowledge {
    match answer {
        DecisionOut::Test(test) => (test.acknowledged_until, test.acknowledge_reason.clone()),
        DecisionOut::Job(job) => (job.acknowledged_until, job.acknowledge_reason.clone()),
    }
}

/// The rows a lapse answered, in the order it answers them: the entity it cleared,
/// the id and the name.
fn named_rows(rows: &[ExpiredDecision]) -> Vec<(EntityKind, i32, String)> {
    rows.iter()
        .map(|row| (row.entity, row.id, row.name.clone()))
        .collect()
}

/// The conversion of a quarantine body into the decision the write is handed: the
/// reason and day count the person gave, the same decision when the body names
/// neither, and a withdrawal that clears even though the release still carries both
/// values. The body is the only shape a route hands [`decision`], so this is where
/// the merged suite reads the pairing from.
///
/// The merged home of
/// `tests/quarantine.rs::a_quarantined_body_becomes_its_quarantine`,
/// `tests/quarantine.rs::a_quarantined_body_without_a_reason_or_expiry_quarantines_with_none`,
/// and
/// `tests/quarantine.rs::an_unquarantined_body_releases_even_with_a_reason_and_expiry`.
#[test]
fn a_quarantine_body_becomes_its_quarantine() {
    assert_eq!(
        decision(body(Some("flaky on arm runners"), Some(3))),
        Decision::SetQuarantine {
            reason: Some("flaky on arm runners".to_owned()),
            expires_in_days: Some(3),
        }
    );
    assert_eq!(
        decision(body(None, None)),
        Decision::SetQuarantine {
            reason: None,
            expires_in_days: None,
        }
    );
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

/// The conversion of an acknowledge body into the decision the write is handed: the
/// reason and day count the person gave, the same decision when the body names no
/// reason, and a withdrawal that clears even though it still carries both values —
/// while reading no day count out of itself, which is what keeps the write from
/// being handed an invented one.
///
/// The merged home of
/// `tests/acknowledge.rs::an_acknowledged_body_becomes_its_acknowledge`,
/// `tests/acknowledge.rs::an_acknowledged_body_without_a_reason_acknowledges_with_none`,
/// `tests/acknowledge.rs::an_unacknowledged_body_clears`, and
/// `tests/acknowledge.rs::an_unacknowledged_body_without_a_day_count_reads_no_day_count`.
#[test]
fn an_acknowledge_body_becomes_its_acknowledge() {
    assert_eq!(
        decision(AcknowledgeIn {
            acknowledged: true,
            reason: Some("owned until the fixture is fixed".to_owned()),
            days: Some(7),
        }),
        Decision::SetAcknowledge {
            reason: Some("owned until the fixture is fixed".to_owned()),
            days: 7,
        }
    );
    assert_eq!(
        decision(AcknowledgeIn {
            acknowledged: true,
            reason: None,
            days: Some(3),
        }),
        Decision::SetAcknowledge {
            reason: None,
            days: 3,
        }
    );
    assert_eq!(
        decision(AcknowledgeIn {
            acknowledged: false,
            reason: Some("stale".to_owned()),
            days: Some(9),
        }),
        Decision::Clear {
            kind: DecisionKind::Acknowledge
        }
    );

    // A withdrawal names no day count, and the conversion reads none: the accessor
    // answers `None` for the body itself, so the write is handed a clearing decision
    // with nothing invented in it.
    let withdrawn = AcknowledgeIn {
        acknowledged: false,
        reason: None,
        days: None,
    };
    assert_eq!(withdrawn.expires_in_days(), None);
    assert_eq!(
        decision(withdrawn),
        Decision::Clear {
            kind: DecisionKind::Acknowledge
        }
    );
}

/// An acknowledged body that carries no day count cannot be sent: the reader requires
/// one. A hand-built one is a reader bug, and the conversion refuses to invent a day
/// count for it.
///
/// The merged home of
/// `tests/acknowledge.rs::an_acknowledged_body_without_a_day_count_refuses_to_invent_one`.
#[test]
#[should_panic(expected = "an acknowledged body carries a day count")]
fn an_acknowledged_body_without_a_day_count_refuses_to_invent_one() {
    let body = AcknowledgeIn {
        acknowledged: true,
        reason: None,
        days: None,
    };
    let _ignored = decision(body);
}

/// What a decision stores, apart from the kind that says whose write stores it.
fn apart_from_kind(decision: &Decision) -> (Option<String>, Option<i64>) {
    match decision {
        Decision::SetQuarantine {
            reason,
            expires_in_days,
        } => (reason.clone(), *expires_in_days),
        Decision::SetAcknowledge { reason, days } => (reason.clone(), Some(*days)),
        Decision::Clear { .. } => (None, None),
    }
}

/// The one conversion answers one value: the same reason and day count arrive as the
/// same decision whatever body carried them, and only `kind` says which write the
/// value belongs to.
///
/// The merged home of
/// `tests/acknowledge.rs::both_decision_bodies_become_one_decision_value`.
#[test]
fn both_decision_bodies_become_one_decision_value() {
    let quarantined = decision(QuarantineIn {
        quarantined: true,
        reason: Some("runner pool flaky".to_owned()),
        expires_in_days: Some(4),
    });
    let acknowledged = decision(AcknowledgeIn {
        acknowledged: true,
        reason: Some("runner pool flaky".to_owned()),
        days: Some(4),
    });
    assert_eq!(
        quarantined,
        Decision::SetQuarantine {
            reason: Some("runner pool flaky".to_owned()),
            expires_in_days: Some(4),
        }
    );
    assert_eq!(
        acknowledged,
        Decision::SetAcknowledge {
            reason: Some("runner pool flaky".to_owned()),
            days: 4,
        }
    );
    assert_eq!(quarantined.kind(), DecisionKind::Quarantine);
    assert_eq!(acknowledged.kind(), DecisionKind::Acknowledge);
    assert_eq!(
        apart_from_kind(&quarantined),
        apart_from_kind(&acknowledged)
    );
}

/// The SET on a Test, for both decisions the Test states: each stores the values the
/// decision names, with the expiry computed from the injected clock, and answers the
/// stored row in the Test's own shape. Setting one decision reaches no column of the
/// other, so a Test carries both at once.
///
/// The merged home of
/// `tests/quarantine.rs::the_write_computes_the_expiry_from_the_injected_clock` and of
/// the storing half of
/// `tests/acknowledge.rs::an_acknowledge_write_stores_and_clears_the_pair`.
#[tokio::test]
async fn a_set_stores_the_expiry_the_clock_computes_on_a_test() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;

    let stored = stored_test(
        write(
            &db,
            EntityKind::Test,
            test.id,
            quarantine(Some("flaky on arm runners"), Some(3)),
        )
        .await,
    );
    assert!(stored.quarantined, "a Test write answers the Test");
    assert_eq!(
        (
            stored.quarantine_reason.as_deref(),
            stored.quarantined_at,
            stored.quarantine_expires_at,
        ),
        (
            Some("flaky on arm runners"),
            Some(at().with_timezone(&Utc)),
            Some((at() + TimeDelta::days(3)).with_timezone(&Utc)),
        ),
        "a Test quarantine stores its reason, its instant, and the expiry the clock computed"
    );

    let stored = stored_test(
        write(
            &db,
            EntityKind::Test,
            test.id,
            acknowledge(Some("known, fix in #12"), 7),
        )
        .await,
    );
    assert_eq!(
        (
            stored.acknowledge_reason.as_deref(),
            stored.acknowledged_until,
        ),
        (
            Some("known, fix in #12"),
            Some((at() + TimeDelta::days(7)).with_timezone(&Utc)),
        ),
        "a Test acknowledgement stores its own pair beside the quarantine"
    );
    assert!(
        stored.quarantined,
        "the acknowledgement left the Test's quarantine standing"
    );

    let row = read_test(&db, test.id).await;
    assert_eq!(
        decisions_of(&row),
        (
            (
                true,
                Some(at()),
                Some("flaky on arm runners".to_owned()),
                Some(at() + TimeDelta::days(3)),
            ),
            (
                Some(at() + TimeDelta::days(7)),
                Some("known, fix in #12".to_owned()),
            ),
        ),
        "both decisions are stored, each in its own columns"
    );
}

/// The same SET on a Job, the entity that states only the acknowledgement: the
/// shared write answers the Job's own leaderboard shape, `acknowledged_until` and
/// `acknowledge_reason` included, and stores the expiry its day count names.
///
/// The merged home of the storing half of
/// `tests/acknowledge.rs::an_acknowledge_write_answers_the_job_in_its_own_shape`.
#[tokio::test]
async fn a_set_answers_a_job_in_its_own_shape() {
    let db = TestDb::new().await.expect("a test database");
    let pipeline = make_pipeline().repo("acme/app").create(&db).await;
    let job = make_job(&pipeline)
        .name("unit")
        .flakiness_score(0.6)
        .create(&db)
        .await;

    let stored = stored_job(
        write(
            &db,
            EntityKind::Job,
            job.id,
            acknowledge(Some("runner pool flaky"), 30),
        )
        .await,
    );
    assert_eq!(stored.id, i64::from(job.id));
    assert_eq!(stored.name, "unit");
    assert_eq!(stored.pipeline, ".github/workflows/ci.yml");
    assert_eq!(
        (
            stored.acknowledge_reason.as_deref(),
            stored.acknowledged_until,
        ),
        (
            Some("runner pool flaky"),
            Some((at() + TimeDelta::days(30)).with_timezone(&Utc)),
        ),
        "the Job answer carries the pair the write stored"
    );

    let row = read_job(&db, job.id).await;
    assert_eq!(
        decisions_of_job(&row),
        (
            Some(at() + TimeDelta::days(30)),
            Some("runner pool flaky".to_owned()),
        ),
        "a Job stores the same acknowledgement pair a Test does"
    );
}

/// A quarantine whose body left the expiry out: the write stores four values, so
/// this pins that each lands in the column the decision names — the flag, the
/// instant, the reason — and `NULL` in the expiry, which is what keeps the row
/// open-ended to the lapse rule.
///
/// The merged home of
/// `tests/quarantine.rs::a_quarantine_without_an_expiry_stores_the_other_three_values`.
#[tokio::test]
async fn an_open_ended_quarantine_stores_the_other_three_values() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;

    let stored = stored_test(
        write(
            &db,
            EntityKind::Test,
            test.id,
            quarantine(Some("flaky on windows"), None),
        )
        .await,
    );
    assert!(stored.quarantined);
    assert_eq!(stored.quarantined_at, Some(at().with_timezone(&Utc)));
    assert_eq!(
        stored.quarantine_reason.as_deref(),
        Some("flaky on windows")
    );
    assert_eq!(stored.quarantine_expires_at, None);

    let row = read_test(&db, test.id).await;
    assert_eq!(
        decisions_of(&row),
        (
            (true, Some(at()), Some("flaky on windows".to_owned()), None,),
            (None, None),
        ),
        "an open-ended quarantine stores three values and a NULL expiry"
    );
}

/// The RE-SET: a second setting decision replaces the first one's reason and
/// expiry, on either entity, and leaves nothing of the first behind — including
/// when the second decision names neither, which is what makes a re-quarantine a
/// withdrawal beside a fresh flag.
///
/// The merged home of `tests/quarantine.rs::a_set_decision_without_values_clears_the_stored_ones`
/// and of the re-setting the acknowledge write pins in
/// `tests/acknowledge.rs::an_acknowledge_write_stores_and_clears_the_pair`.
#[tokio::test]
async fn a_re_set_leaves_nothing_of_the_decision_it_replaces() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let pipeline = make_pipeline().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;
    let job = make_job(&pipeline).name("unit").create(&db).await;

    // Both entities state the acknowledgement pair, so both take a re-set. A
    // quarantine is refused for a Job, which is its own case below.
    for (kind, id) in [(EntityKind::Test, test.id), (EntityKind::Job, job.id)] {
        write_and_drop(&db, kind, id, acknowledge(Some("known, fix in #12"), 7)).await;
        let answer = write(&db, kind, id, acknowledge(Some("reowned"), 14)).await;
        assert_eq!(
            answered_pair(&answer),
            (
                Some((at() + TimeDelta::days(14)).with_timezone(&Utc)),
                Some("reowned".to_owned()),
            ),
            "the second set answers the values it stored, for {kind:?}"
        );
    }

    let row = read_test(&db, test.id).await;
    assert_eq!(
        decisions_of(&row).1,
        (Some(at() + TimeDelta::days(14)), Some("reowned".to_owned()),),
        "the second acknowledgement replaced the first"
    );
    let row = read_job(&db, job.id).await;
    assert_eq!(
        decisions_of_job(&row),
        (Some(at() + TimeDelta::days(14)), Some("reowned".to_owned()),),
        "the second acknowledgement replaced the first on the Job too"
    );

    // The Test's quarantine, re-set by a decision that names neither a reason nor
    // an expiry: the flag and the instant it stores stand, and no value of the first
    // decision survives.
    write_and_drop(
        &db,
        EntityKind::Test,
        test.id,
        quarantine(Some("flaky on arm runners"), Some(3)),
    )
    .await;
    let stored = stored_test(write(&db, EntityKind::Test, test.id, quarantine(None, None)).await);
    assert!(stored.quarantined);
    assert_eq!(stored.quarantine_reason, None);
    assert_eq!(stored.quarantine_expires_at, None);

    let row = read_test(&db, test.id).await;
    assert_eq!(
        decisions_of(&row).0,
        (true, Some(at()), None, None),
        "the second quarantine stored its own flag and instant and nothing of the first"
    );
}

/// The CLEAR: a withdrawal stores nothing — `NULL` in every column the decision
/// owns, the quarantine flag the one value that says it is gone — for either
/// decision on either entity, so a stale reason or expiry cannot outlive it.
///
/// The merged home of the clearing half of
/// `tests/acknowledge.rs::an_acknowledge_write_stores_and_clears_the_pair`, of the
/// clearing half of
/// `tests/acknowledge.rs::an_acknowledge_write_answers_the_job_in_its_own_shape`,
/// and of the release the lapse rule is measured against in
/// `tests/quarantine.rs::an_expired_quarantine_leaves_exactly_what_a_release_leaves`.
#[tokio::test]
async fn a_clear_leaves_no_stored_value_for_either_decision() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let pipeline = make_pipeline().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;
    let job = make_job(&pipeline).name("unit").create(&db).await;

    for (kind, id) in [(EntityKind::Test, test.id), (EntityKind::Job, job.id)] {
        write_and_drop(&db, kind, id, acknowledge(Some("known, fix in #12"), 7)).await;
        let answer = write(&db, kind, id, clear(DecisionKind::Acknowledge)).await;
        assert_eq!(
            answered_pair(&answer),
            (None, None),
            "the withdrawal answers the empty pair it stored, for {kind:?}"
        );
    }

    let row = read_test(&db, test.id).await;
    assert_eq!(
        decisions_of(&row).1,
        (None, None),
        "a withdrawn acknowledgement stores no expiry and no reason"
    );
    let row = read_job(&db, job.id).await;
    assert_eq!(
        decisions_of_job(&row),
        (None, None),
        "a withdrawn acknowledgement stores nothing on a Job either"
    );

    write_and_drop(
        &db,
        EntityKind::Test,
        test.id,
        quarantine(Some("flaky on arm runners"), Some(3)),
    )
    .await;
    let stored = stored_test(
        write(
            &db,
            EntityKind::Test,
            test.id,
            clear(DecisionKind::Quarantine),
        )
        .await,
    );
    assert!(
        !stored.quarantined,
        "the withdrawal answers the flag it stored"
    );

    let row = read_test(&db, test.id).await;
    assert_eq!(
        decisions_of(&row).0,
        (false, None, None, None),
        "a released quarantine keeps only the flag, and keeps it false"
    );
}

/// The fixtures both sides of a maintenance round share: a Test carrying a
/// three-day quarantine and a seven-day acknowledgement, and a Job carrying a
/// seven-day acknowledgement, each written through the shared interface so every
/// expiry is a stated distance from `at()`.
async fn store_both_decisions(db: &TestDb, test_id: i32, job_id: i32) {
    write_and_drop(
        db,
        EntityKind::Test,
        test_id,
        quarantine(Some("flaky on arm runners"), Some(3)),
    )
    .await;
    write_and_drop(
        db,
        EntityKind::Test,
        test_id,
        acknowledge(Some("known, fix in #12"), 7),
    )
    .await;
    write_and_drop(
        db,
        EntityKind::Job,
        job_id,
        acknowledge(Some("runner pool flaky"), 7),
    )
    .await;
}

/// The stated values all three fixtures above hold before any round runs.
fn expected_decisions() -> (QuarantineColumns, AcknowledgeColumns, AcknowledgeColumns) {
    (
        (
            true,
            Some(at()),
            Some("flaky on arm runners".to_owned()),
            Some(at() + TimeDelta::days(3)),
        ),
        (
            Some(at() + TimeDelta::days(7)),
            Some("known, fix in #12".to_owned()),
        ),
        (
            Some(at() + TimeDelta::days(7)),
            Some("runner pool flaky".to_owned()),
        ),
    )
}

/// The expiry BEFORE the round: the shared lapse path, run at an instant that has
/// not reached the stated expiry, clears nothing — it answers no row for either
/// decision, and every stored value stands.
///
/// The merged home of the half of
/// `tests/quarantine.rs::an_expired_quarantine_leaves_exactly_what_a_release_leaves`
/// that a round before the expiry leaves untested.
#[tokio::test]
async fn a_round_before_the_expiry_clears_nothing() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let pipeline = make_pipeline().create(&db).await;
    let test = make_test_case(&project)
        .name("test_unexpired")
        .create(&db)
        .await;
    let job = make_job(&pipeline).name("unit").create(&db).await;
    store_both_decisions(&db, test.id, job.id).await;
    let (quarantine_before, test_ack_before, job_ack_before) = expected_decisions();

    let before = at() + TimeDelta::days(1);
    let quarantines = clear_expired(db.connection(), DecisionKind::Quarantine, before)
        .await
        .expect("the quarantine lapse runs");
    let acknowledgements = clear_expired(db.connection(), DecisionKind::Acknowledge, before)
        .await
        .expect("the acknowledgement lapse runs");

    assert!(
        named_rows(&quarantines).is_empty(),
        "a round before the expiry answers no quarantine: {quarantines:?}"
    );
    assert!(
        named_rows(&acknowledgements).is_empty(),
        "a round before the expiry answers no acknowledgement: {acknowledgements:?}"
    );

    let row = read_test(&db, test.id).await;
    assert_eq!(
        decisions_of(&row),
        (quarantine_before, test_ack_before),
        "the Test keeps both decisions the write stored"
    );
    let row = read_job(&db, job.id).await;
    assert_eq!(
        decisions_of_job(&row),
        job_ack_before,
        "the Job keeps the acknowledgement the write stored"
    );
}

/// The expiry AFTER the round: at an instant past the stated expiry the shared
/// lapse path clears the lapsed quarantine and the lapsed acknowledgement on both
/// entities, answers each as a named row, and leaves exactly what a hand-cleared
/// decision leaves — the same four quarantine columns and the same acknowledge pair.
///
/// The merged home of
/// `tests/quarantine.rs::an_expired_quarantine_leaves_exactly_what_a_release_leaves`.
#[tokio::test]
async fn a_round_after_the_expiry_leaves_exactly_what_a_release_leaves() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let pipeline = make_pipeline().create(&db).await;
    let released = make_test_case(&project)
        .name("test_released")
        .create(&db)
        .await;
    let released_job = make_job(&pipeline).name("released").create(&db).await;
    let lapsed = make_test_case(&project)
        .name("test_lapsed")
        .create(&db)
        .await;
    let lapsed_job = make_job(&pipeline).name("lapsed").create(&db).await;

    // The released pair: the same decisions, set and then withdrawn by hand. They
    // are what the lapse has to leave behind.
    store_both_decisions(&db, released.id, released_job.id).await;
    write_and_drop(
        &db,
        EntityKind::Test,
        released.id,
        clear(DecisionKind::Quarantine),
    )
    .await;
    write_and_drop(
        &db,
        EntityKind::Test,
        released.id,
        clear(DecisionKind::Acknowledge),
    )
    .await;
    write_and_drop(
        &db,
        EntityKind::Job,
        released_job.id,
        clear(DecisionKind::Acknowledge),
    )
    .await;
    let after_release = decisions_of(&read_test(&db, released.id).await);
    assert_eq!(
        after_release,
        ((false, None, None, None), (None, None)),
        "a hand-cleared Test stores nothing for either decision"
    );

    store_both_decisions(&db, lapsed.id, lapsed_job.id).await;
    let after = at() + TimeDelta::days(10);

    let quarantines = clear_expired(db.connection(), DecisionKind::Quarantine, after)
        .await
        .expect("the quarantine lapse runs");
    let acknowledgements = clear_expired(db.connection(), DecisionKind::Acknowledge, after)
        .await
        .expect("the acknowledgement lapse runs");

    // The lapse answers the shared named row, not a tuple: the entity it cleared,
    // the id and the name. A quarantine is always a Test; an acknowledgement names
    // the Test first and the Job after, the order the lapse walks them.
    assert_eq!(
        named_rows(&quarantines),
        vec![(EntityKind::Test, lapsed.id, "test_lapsed".to_owned())],
        "the lapse names the Test whose quarantine it cleared: {quarantines:?}"
    );
    assert_eq!(
        named_rows(&acknowledgements),
        vec![
            (EntityKind::Test, lapsed.id, "test_lapsed".to_owned()),
            (EntityKind::Job, lapsed_job.id, "lapsed".to_owned()),
        ],
        "the lapse names every row whose acknowledgement it cleared: {acknowledgements:?}"
    );

    let after_lapse = decisions_of(&read_test(&db, lapsed.id).await);
    assert_eq!(
        after_lapse, after_release,
        "a lapsed Test is exactly what a hand-cleared Test leaves"
    );
    let released_job_row = decisions_of_job(&read_job(&db, released_job.id).await);
    let lapsed_job_row = decisions_of_job(&read_job(&db, lapsed_job.id).await);
    assert_eq!(
        lapsed_job_row, released_job_row,
        "a lapsed Job is exactly what a hand-cleared Job leaves"
    );
    assert_eq!(
        released_job_row,
        (None, None),
        "and what it leaves is nothing at all: no expiry, no reason"
    );
}

/// The acknowledge-only pairing: a Job states no quarantine columns, so the shared
/// write refuses a quarantine named for one before any statement runs and the Job
/// keeps every column it had. The routes name a Test for a quarantine, so only a
/// caller that builds the pairing itself reaches this.
///
/// The merged home of `tests/quarantine.rs::a_quarantine_named_for_a_job_is_refused`.
#[tokio::test]
async fn a_quarantine_named_for_a_job_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let pipeline = make_pipeline().create(&db).await;
    let job = make_job(&pipeline).name("unit").create(&db).await;
    let before = read_job(&db, job.id).await;

    let refused = set_decision(
        db.connection(),
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::legacy_token(),
        None,
        EntityKind::Job,
        i64::from(job.id),
        quarantine(Some("flaky on arm runners"), Some(3)),
        &settings(),
    )
    .await
    .expect_err("a Job states no quarantine columns");

    let DbError::DecisionWithoutColumns { entity, decision } = refused else {
        panic!("expected a no-columns refusal, got {refused:?}");
    };
    assert_eq!(entity, "jobs");
    assert_eq!(decision, "quarantine");

    let after = read_job(&db, job.id).await;
    assert_eq!(
        after, before,
        "the refused write reached no column of the Job row"
    );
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
///
/// The merged home of
/// `tests/quarantine.rs::a_refused_update_surfaces_as_a_database_error`.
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
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::legacy_token(),
        None,
        EntityKind::Test,
        i64::from(test.id),
        quarantine(Some("flaky on arm runners"), Some(3)),
        &settings(),
    )
    .await
    .expect_err("the trigger refuses the write's statement");

    assert!(
        matches!(refused, DbError::Database(_)),
        "a refused statement is a database error, got {refused:?}"
    );

    let stored = read_test(&db, test.id).await;
    assert!(!stored.quarantined, "the refused write stored nothing");
    assert_eq!(stored.quarantined_at, None);
    assert_eq!(stored.quarantine_reason, None);
    assert_eq!(stored.quarantine_expires_at, None);
}

/// The one write reads before it stores, so a decision for a row that is already
/// gone answers `None`: the Test a person decided about was deleted first, and
/// there is no stored row to answer.
///
/// The merged home of
/// `tests/quarantine.rs::a_decision_for_a_deleted_test_answers_none`.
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
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::legacy_token(),
        None,
        EntityKind::Test,
        i64::from(test.id),
        quarantine(Some("flaky on arm runners"), Some(3)),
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
///
/// The merged home of
/// `tests/quarantine.rs::a_read_the_database_refuses_surfaces_as_a_database_error`.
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
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::legacy_token(),
        None,
        EntityKind::Test,
        i64::from(test.id),
        quarantine(Some("flaky on arm runners"), Some(3)),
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
///
/// The merged home of
/// `tests/quarantine.rs::a_stored_status_this_version_does_not_write_is_reported`.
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
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::legacy_token(),
        None,
        EntityKind::Test,
        i64::from(test.id),
        quarantine(Some("flaky on arm runners"), Some(3)),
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
///
/// The merged home of
/// `tests/quarantine.rs::a_read_back_the_database_refuses_surfaces_as_a_database_error`.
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
        &flakeradar_core::auth::Scope::all(),
        &flakeradar_core::auth::Caller::legacy_token(),
        None,
        EntityKind::Test,
        i64::from(test.id),
        quarantine(Some("flaky on arm runners"), Some(3)),
        &settings(),
    )
    .await
    .expect_err("the tables the read back joins are gone");

    assert!(
        matches!(refused, DbError::Database(_)),
        "a refused read back is a database error, got {refused:?}"
    );
}
