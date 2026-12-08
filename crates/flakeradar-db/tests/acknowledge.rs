//! The shared decision conversion, read from an acknowledge body: the body
//! becomes the decision it describes, with the day count the reader required. The
//! write itself is pinned by the HTTP tests over the routes.

// Rust guideline compliant 2026-07-21

use flakeradar_core::dto::{AcknowledgeIn, QuarantineIn};
use flakeradar_db::decision::{Decision, DecisionBody, DecisionKind, decision};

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
