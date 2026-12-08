//! The shared decision, read from both sides: the conversion that turns an
//! acknowledge body into the decision it describes, with the day count the reader
//! required, and the one write that stores the pair the decision names. The HTTP
//! tests over the routes pin the same write's body on the wire.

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
    decision::{Decision, DecisionBody, DecisionKind, DecisionOut, decision, set_decision},
    entities::{jobs, test_cases},
    reads::ReadSettings,
};
use flakeradar_test_support::{
    FixedClock, TestDb, make_job, make_pipeline, make_project, make_test_case,
};
use sea_orm::EntityTrait as _;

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

/// The shared write, for either scored entity: the decision an acknowledge route
/// hands it, answered in the row's own shape.
async fn write(db: &TestDb, kind: EntityKind, id: i32, decision: Decision) -> DecisionOut {
    set_decision(db.connection(), kind, i64::from(id), decision, &settings())
        .await
        .expect("the write")
        .expect("the row exists")
}

/// The Test an acknowledgement answered: a Test row answers no other shape.
fn stored_test(answer: DecisionOut) -> TestOut {
    let DecisionOut::Test(test) = answer else {
        panic!("a Test write answers the Test shape, got {answer:?}");
    };
    test
}

/// The Job an acknowledgement answered, in the Job's own leaderboard shape.
fn stored_job(answer: DecisionOut) -> JobOut {
    let DecisionOut::Job(job) = answer else {
        panic!("a Job write answers the Job shape, got {answer:?}");
    };
    job
}

#[test]
fn an_acknowledged_body_becomes_its_acknowledge() {
    let body = AcknowledgeIn {
        acknowledged: true,
        reason: Some("owned until the fixture is fixed".to_owned()),
        days: Some(7),
    };
    assert_eq!(
        decision(body),
        Decision::Set {
            kind: DecisionKind::Acknowledge,
            reason: Some("owned until the fixture is fixed".to_owned()),
            expires_in_days: Some(7),
        }
    );
}

#[test]
fn an_acknowledged_body_without_a_reason_acknowledges_with_none() {
    let body = AcknowledgeIn {
        acknowledged: true,
        reason: None,
        days: Some(3),
    };
    assert_eq!(
        decision(body),
        Decision::Set {
            kind: DecisionKind::Acknowledge,
            reason: None,
            expires_in_days: Some(3),
        }
    );
}

#[test]
fn an_unacknowledged_body_clears() {
    let body = AcknowledgeIn {
        acknowledged: false,
        reason: Some("stale".to_owned()),
        days: Some(9),
    };
    assert_eq!(
        decision(body),
        Decision::Clear {
            kind: DecisionKind::Acknowledge
        }
    );
}

/// A withdrawal names no day count, and the conversion reads none: the accessor
/// answers `None` for the body itself, so the write is handed a clearing decision
/// with nothing invented in it.
#[test]
fn an_unacknowledged_body_without_a_day_count_reads_no_day_count() {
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

/// An acknowledged body that carries no day count cannot be sent: the reader
/// requires one. A hand-built one is a reader bug, and the conversion refuses to
/// invent a day count for it.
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
        Decision::Set {
            reason,
            expires_in_days,
            ..
        } => (reason.clone(), *expires_in_days),
        Decision::Clear { .. } => (None, None),
    }
}

/// The one conversion answers one value: the same reason and day count arrive as
/// the same decision whatever body carried them, and only `kind` says which write
/// the value belongs to.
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
        Decision::Set {
            kind: DecisionKind::Quarantine,
            reason: Some("runner pool flaky".to_owned()),
            expires_in_days: Some(4),
        }
    );
    assert_eq!(
        acknowledged,
        Decision::Set {
            kind: DecisionKind::Acknowledge,
            reason: Some("runner pool flaky".to_owned()),
            expires_in_days: Some(4),
        }
    );
    assert_eq!(quarantined.kind(), DecisionKind::Quarantine);
    assert_eq!(acknowledged.kind(), DecisionKind::Acknowledge);
    assert_eq!(
        apart_from_kind(&quarantined),
        apart_from_kind(&acknowledged)
    );
}

/// The one write stores the acknowledge pair on a Test and clears it again: the
/// expiry comes from the injected clock, and a withdrawal leaves both columns
/// `NULL` rather than the values the first write stored.
#[tokio::test]
async fn an_acknowledge_write_stores_and_clears_the_pair() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().create(&db).await;
    let test = make_test_case(&project)
        .name("test_flaky")
        .create(&db)
        .await;
    let acknowledge = |reason: Option<&str>, days: Option<i64>| Decision::Set {
        kind: DecisionKind::Acknowledge,
        reason: reason.map(str::to_owned),
        expires_in_days: days,
    };

    let stored = stored_test(
        write(
            &db,
            EntityKind::Test,
            test.id,
            acknowledge(Some("known, fix in #12"), Some(7)),
        )
        .await,
    );
    assert_eq!(
        stored.acknowledge_reason.as_deref(),
        Some("known, fix in #12")
    );
    assert_eq!(
        stored.acknowledged_until,
        Some((at() + TimeDelta::days(7)).with_timezone(&Utc))
    );

    let stored = test_cases::Entity::find_by_id(test.id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    assert_eq!(
        stored.acknowledge_reason.as_deref(),
        Some("known, fix in #12")
    );
    assert_eq!(stored.acknowledged_until, Some(at() + TimeDelta::days(7)));

    let _ignored = write(
        &db,
        EntityKind::Test,
        test.id,
        Decision::Clear {
            kind: DecisionKind::Acknowledge,
        },
    )
    .await;
    let stored = test_cases::Entity::find_by_id(test.id)
        .one(db.connection())
        .await
        .expect("the Test reads")
        .expect("the Test exists");
    assert_eq!(stored.acknowledge_reason, None);
    assert_eq!(stored.acknowledged_until, None);
}

/// The same write answers a Job in the Job's own shape: the caller asked for one
/// entity and gets that entity's leaderboard row, `acknowledged_until` and
/// `acknowledge_reason` included, and clears them again.
#[tokio::test]
async fn an_acknowledge_write_answers_the_job_in_its_own_shape() {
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
            Decision::Set {
                kind: DecisionKind::Acknowledge,
                reason: Some("runner pool flaky".to_owned()),
                expires_in_days: Some(30),
            },
        )
        .await,
    );
    assert_eq!(stored.id, i64::from(job.id));
    assert_eq!(stored.name, "unit");
    assert_eq!(stored.pipeline, ".github/workflows/ci.yml");
    assert_eq!(
        stored.acknowledge_reason.as_deref(),
        Some("runner pool flaky")
    );
    assert_eq!(
        stored.acknowledged_until,
        Some((at() + TimeDelta::days(30)).with_timezone(&Utc))
    );

    let stored = jobs::Entity::find_by_id(job.id)
        .one(db.connection())
        .await
        .expect("the Job reads")
        .expect("the Job exists");
    assert_eq!(
        stored.acknowledge_reason.as_deref(),
        Some("runner pool flaky")
    );
    assert_eq!(stored.acknowledged_until, Some(at() + TimeDelta::days(30)));

    let stored = stored_job(
        write(
            &db,
            EntityKind::Job,
            job.id,
            Decision::Clear {
                kind: DecisionKind::Acknowledge,
            },
        )
        .await,
    );
    assert_eq!(stored.acknowledge_reason, None);
    assert_eq!(stored.acknowledged_until, None);

    let stored = jobs::Entity::find_by_id(job.id)
        .one(db.connection())
        .await
        .expect("the Job reads")
        .expect("the Job exists");
    assert_eq!(stored.acknowledge_reason, None);
    assert_eq!(stored.acknowledged_until, None);
}
