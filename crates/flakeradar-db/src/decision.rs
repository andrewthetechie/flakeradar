//! The decision one human makes about one row, shared by the two bodies that
//! carry it: what they decided, the reason and day count they gave, and the one
//! write that stores either decision.
//!
//! [`decision`] turns either request body into one [`Decision`], so a write sees
//! the decision and never the flag the body stated beside it. A [`DecisionKind`]
//! is the key a write picks its columns by, and the entity descriptor states
//! them: a quarantine owns four Test columns, an acknowledgement two columns on
//! each scored table.
//!
//! [`set_decision`] is the one write both decisions go through. It reads the row,
//! stores the columns its [`DecisionKind`] names, and answers the stored row in
//! that entity's own response shape, so a route serves what its `utoipa` path
//! documents without naming a column. [`clear_expired`] is the one lapse both
//! decisions go through: it runs the clear each decision states and answers every
//! cleared row in one shape, so the retention loop logs either decision the same
//! way.
//!
//! [`DecisionKind::expiry`] states how each decision's expiry takes effect, and it
//! is the one place that says so: an Acknowledge is compared against its stored
//! instant when a row is read, while a Quarantine is the one boolean stored per
//! Test (ADR 0011, `docs/adr/0011-quarantine-gate-mode.md`), which a maintenance
//! round clears once the instant passes. A reader of a stored row — a listing
//! filter, the filing gate, the digest's expiring-quarantine list — asks the
//! mechanism for its columns and clauses rather than spelling a column of its own.
//!
//! Which body must carry a day count is each body's own reader rule: an
//! acknowledgement always does, a quarantine may carry none. Each [`Decision`]
//! variant states the values its decision can be built from, so the write only
//! ever sees a day count where one is required, and the reading of a body stays
//! in that body's [`DecisionBody`] implementation, never in a route.

// Rust guideline compliant 2026-07-21

use chrono::Duration;
use flakeradar_core::{
    auth::{AuditOutcome, Caller, Scope as AccessScope},
    dto::{AcknowledgeIn, JobOut, QuarantineIn, TestOut},
    model::EntityKind,
};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ConnectionTrait, DbBackend, Statement, TransactionSession as _, TransactionTrait, Value,
};
use serde::Serialize;

use crate::audit::{self, AuditRecord};
use crate::entity::{EntityOut, entity, entity_out, entity_row};
use crate::error::DbError;
use crate::reads::ReadSettings;
use crate::sql::{Fragment, get};

/// Which of a human's two decisions a value carries: whose columns the write
/// stores it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    /// The Test-only quarantine decision.
    Quarantine,
    /// The Test and Job acknowledgement decision.
    Acknowledge,
}

impl DecisionKind {
    /// The decision's name, as the entity descriptor spells it and as an error
    /// that names the pairing states it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Quarantine => "quarantine",
            Self::Acknowledge => "acknowledge",
        }
    }

    /// How this decision's expiry takes effect, stated once for every reader of a
    /// stored row: the read filter, the filing gate and the digest each ask this
    /// instead of naming a column of their own.
    #[must_use]
    pub const fn expiry(self) -> Expiry {
        match self {
            // ADR 0011 (`docs/adr/0011-quarantine-gate-mode.md`): what says a Test
            // is quarantined is the one boolean stored per Test, and a maintenance
            // round clears that boolean once the instant passes. A read therefore
            // asks the boolean and never the date it leaves behind.
            Self::Quarantine => Expiry::ByMaintenance {
                flag: "quarantined",
                instant: "quarantine_expires_at",
            },
            // An acknowledgement stores no flag, so a read compares the instant the
            // write stored.
            Self::Acknowledge => Expiry::AtRead {
                instant: "acknowledged_until",
            },
        }
    }

    /// The condition for a live decision of this kind over the row aliased `alias`:
    /// the stated expiry instant, still in the future at `now`.
    ///
    /// Only a read-time expiry has one: [`Expiry::AtRead`] is the mechanism this
    /// clause states, and what the read filters and the filing gate ask. The
    /// fragment carries the instant as its own value, so no caller has to know where
    /// the clause lands: a listing and a filing gate embed it at different positions
    /// and each gets its own placeholder (ADR 0014,
    /// `docs/adr/0014-positional-binds-renumbered-on-embed.md`).
    #[must_use]
    pub(crate) fn live_condition(self, alias: &str, now: DateTimeWithTimeZone) -> Fragment {
        let instant = self.expiry().instant_column();
        let mut fragment = Fragment::new(format!("{alias}.{instant} > $1"));
        fragment.bind(Value::from(now));
        fragment
    }

    /// The condition for a lapsed or absent decision of this kind over the row
    /// aliased `alias`: everything [`Self::live_condition`] rejects, parenthesized so
    /// an `OR` in the surrounding statement cannot read past it. Like
    /// [`Self::live_condition`] it carries the instant as its one value, so its
    /// caller embeds it instead of naming a position.
    #[must_use]
    pub(crate) fn lapsed_condition(self, alias: &str, now: DateTimeWithTimeZone) -> Fragment {
        let instant = self.expiry().instant_column();
        let mut fragment = Fragment::new(format!(
            "({alias}.{instant} IS NULL OR {alias}.{instant} <= $1)"
        ));
        fragment.bind(Value::from(now));
        fragment
    }
}

/// How one decision's expiry takes effect, as the decision's interface states it.
///
/// The two decisions lapse differently, and every reader of a stored row has to know
/// which way: whether a row still carries a decision is either a comparison made when
/// the row is read, or a fact the row stores until maintenance changes it. The
/// variant names the columns that hold each, so a clause or a filter built from an
/// `Expiry` can only name a column the write stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expiry {
    /// The stored instant is what a read compares, at the moment the row is read: a
    /// row past its instant has already stopped carrying the decision, however long
    /// the stored value stays.
    AtRead {
        /// The stored instant a read compares against its own clock.
        instant: &'static str,
    },
    /// The decision is one stored flag that says what a row is, and a maintenance
    /// round clears that flag once the instant passes — ADR 0011
    /// (`docs/adr/0011-quarantine-gate-mode.md`), which keeps a Quarantine one
    /// boolean per Test so that a workflow that skips and one that gates read the
    /// same fact. A read asks the flag and never the instant, because a flag whose
    /// instant has passed is on its way to being cleared rather than already gone.
    ByMaintenance {
        /// The stored flag a read asks.
        flag: &'static str,
        /// The stored instant whose passing maintenance clears the flag on.
        instant: &'static str,
    },
}

impl Expiry {
    /// The column a read of the decision asks: the instant for a [`Self::AtRead`]
    /// expiry, the stored flag for a [`Self::ByMaintenance`] one.
    #[must_use]
    pub(crate) const fn read_column(self) -> &'static str {
        match self {
            Self::AtRead { instant } => instant,
            Self::ByMaintenance { flag, .. } => flag,
        }
    }

    /// The stored instant an expiry is measured against: the one a read compares for
    /// a [`Self::AtRead`] expiry, and the one whose passing clears the flag for a
    /// [`Self::ByMaintenance`] one.
    #[must_use]
    pub(crate) const fn instant_column(self) -> &'static str {
        match self {
            Self::AtRead { instant } | Self::ByMaintenance { instant, .. } => instant,
        }
    }
}

/// One row [`clear_expired`] cleared, named for the caller that logs it.
///
/// Both decisions answer this one row, so the lapse of a quarantine and that of an
/// acknowledgement are logged from the same fields: the entity the row belongs to,
/// its id and its name. A row is named rather than returned as a tuple, because
/// the two decisions live on different tables and only the entity says which one
/// a log line names.
#[derive(Debug, Clone)]
pub struct ExpiredDecision {
    /// Whether the cleared row was a Test or a Job.
    pub entity: EntityKind,
    /// The cleared row's id.
    pub id: i32,
    /// The cleared row's name.
    pub name: String,
}

/// The columns the decision stores, in the order a decision binds its values.
///
/// The entity descriptor is what states them, so this only asks: a quarantine
/// answers the Test's four columns and `None` for a Job, which states no
/// quarantine columns at all. A pairing this answers `None` for is one no route
/// can build, and the write refuses it rather than run an `UPDATE` that would set
/// nothing.
pub(crate) fn columns(kind: EntityKind, which: DecisionKind) -> Option<&'static [&'static str]> {
    let descriptor = entity(kind);
    match which {
        DecisionKind::Quarantine => descriptor.quarantine,
        DecisionKind::Acknowledge => Some(descriptor.acknowledge),
    }
}

/// One human's decision about one row: set with a reason and an expiry, or
/// cleared.
///
/// Which values a setting decision carries is part of the variant, so the pairing
/// one decision cannot mean — an acknowledgement with no day count — has no
/// spelling here. The day count is optional exactly where a body may leave it
/// out: see [`DecisionBody::expires_in_days`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Store a quarantine: the reason, and the expiry a quarantine body may
    /// leave out.
    SetQuarantine {
        /// Why the human quarantined it.
        reason: Option<String>,
        /// How many days it lasts, when the body named a day count.
        expires_in_days: Option<i64>,
    },
    /// Store an acknowledgement: the reason and the day count an acknowledge
    /// body always names.
    SetAcknowledge {
        /// Why the human acknowledged it.
        reason: Option<String>,
        /// How many days it lasts.
        days: i64,
    },
    /// Clear whatever that decision stores.
    Clear {
        /// Which decision the human withdrew.
        kind: DecisionKind,
    },
}

impl Decision {
    /// The decision this value carries: the key a write picks its columns by.
    #[must_use]
    pub const fn kind(&self) -> DecisionKind {
        match self {
            Self::SetQuarantine { .. } => DecisionKind::Quarantine,
            Self::SetAcknowledge { .. } => DecisionKind::Acknowledge,
            Self::Clear { kind } => *kind,
        }
    }

    /// The action name a decision records for `kind`.
    #[must_use]
    pub const fn action(&self, kind: EntityKind) -> &'static str {
        match (self, kind) {
            (Self::SetQuarantine { .. }, _) => "test.quarantine",
            (
                Self::Clear {
                    kind: DecisionKind::Quarantine,
                },
                _,
            ) => "test.unquarantine",
            (Self::SetAcknowledge { .. }, EntityKind::Test) => "test.acknowledge",
            (Self::SetAcknowledge { .. }, EntityKind::Job) => "job.acknowledge",
            (
                Self::Clear {
                    kind: DecisionKind::Acknowledge,
                },
                EntityKind::Test,
            ) => "test.unacknowledge",
            (
                Self::Clear {
                    kind: DecisionKind::Acknowledge,
                },
                EntityKind::Job,
            ) => "job.unacknowledge",
        }
    }

    /// The values this decision stores, one per column the descriptor states for
    /// its kind and in that order: the four quarantine columns a Test states, or
    /// the acknowledge pair both scored tables state.
    ///
    /// A clearing decision answers `NULL` for every column but the quarantine
    /// flag, which it stores `false`, so a re-quarantine or a withdrawal never
    /// leaves a stale reason or expiry behind. A setting acknowledgement always
    /// answers a stored expiry beside its reason, which is why its day count is
    /// not optional. The expiry comes from `now`, the caller's settings clock, so
    /// the instant is stated rather than waited for.
    pub(crate) fn values(self, now: DateTimeWithTimeZone) -> Vec<Value> {
        match self {
            Self::SetQuarantine {
                reason,
                expires_in_days,
            } => vec![
                Value::from(true),
                Value::from(Some(now)),
                Value::from(reason),
                Value::from(expires_in_days.map(|days| now + Duration::days(days))),
            ],
            Self::SetAcknowledge { reason, days } => {
                vec![Value::from(now + Duration::days(days)), Value::from(reason)]
            }
            Self::Clear { kind } => match kind {
                DecisionKind::Quarantine => vec![
                    Value::from(false),
                    Value::from(None::<DateTimeWithTimeZone>),
                    Value::from(None::<String>),
                    Value::from(None::<DateTimeWithTimeZone>),
                ],
                DecisionKind::Acknowledge => vec![
                    Value::from(None::<DateTimeWithTimeZone>),
                    Value::from(None::<String>),
                ],
            },
        }
    }

    /// The setting decision one kind and the values a body gave describe.
    ///
    /// The variant-per-kind match is stated here, once, in a function no body type
    /// is generic over: a body's reader states the values it carries, and this
    /// states the variant those values belong to.
    fn set(kind: DecisionKind, reason: Option<String>, days: Option<i64>) -> Self {
        match kind {
            DecisionKind::Quarantine => Self::SetQuarantine {
                reason,
                expires_in_days: days,
            },
            DecisionKind::Acknowledge => Self::SetAcknowledge {
                reason,
                days: acknowledged_days(days),
            },
        }
    }
}

/// What a decision or its withdrawal answered: the target's own response shape.
///
/// A caller asks for one target and gets that target's row, so the variant is
/// settled by the query that ran and no handler has to guess. `untagged` means the
/// wire is the wrapped DTO exactly: the same `TestOut` or `JobOut` body its
/// leaderboard serves, which is why the routes answer `Json<DecisionOut>` rather
/// than reaching into a variant. `utoipa` still names the concrete body per route.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum DecisionOut {
    /// A Test, in the leaderboard shape.
    Test(TestOut),
    /// A Job, in the leaderboard shape.
    Job(JobOut),
}

/// Stores a human's decision for one row, whichever of the two it is, and
/// answers the stored row in that entity's own shape.
///
/// This is the one decision write: the entity's columns come from the descriptor
/// and the values from the decision, in the descriptor's order, and the statement
/// from the two joined, so no caller spells an `UPDATE`. The row is read before
/// the write, stored, and read again and mapped, so the answer is the stored row
/// rather than a patched copy of it. Answers `None` when the row is gone, whether
/// before the write or between the write and the re-read.
///
/// # Errors
///
/// Returns [`DbError::DecisionWithoutColumns`] when the entity states no columns
/// for the decision — a quarantine named for a Job — before any statement runs,
/// so the refused pairing stores nothing. Returns [`DbError::Database`] when a
/// statement fails.
#[expect(
    clippy::too_many_arguments,
    reason = "the write names the Access Scope, Caller, IP, target, decision and read settings"
)]
#[tracing::instrument(target = "flakeradar_otel", name = "set decision", skip_all, fields(db.operation.name = "set decision"))]
pub async fn set_decision(
    db: &(impl ConnectionTrait + TransactionTrait),
    access: &AccessScope,
    caller: &Caller,
    ip: Option<&str>,
    kind: EntityKind,
    entity_id: i64,
    decision: Decision,
    settings: &ReadSettings,
) -> Result<Option<DecisionOut>, DbError> {
    let table = entity(kind).table;
    let which = decision.kind();
    let action = decision.action(kind);
    let now = settings.clock.now();
    let values = decision.values(now);
    // Both refusals of a pairing the descriptor does not state — no columns at
    // all, or not one column per stored value — arrive here, before the first
    // statement, so a refused write stores nothing.
    let set_columns = columns(kind, which)
        .filter(|stated| stated.len() == values.len())
        .ok_or_else(|| DbError::DecisionWithoutColumns {
            entity: table,
            decision: which.as_str(),
        })?;
    let transaction = db.begin().await?;
    // A decision for a row that is gone or outside the Access Scope answers
    // `None`: this read is what states whether there is a row to store it for.
    let Some(row) = entity_row(&transaction, kind, entity_id, settings).await? else {
        transaction.rollback().await?;
        return Ok(None);
    };
    let repo: String = get(&row, "repo_name")?;
    if !access.contains(&repo) {
        transaction.rollback().await?;
        return Ok(None);
    }
    // One bind holder for the statement: the id first, so the `SET` placeholders
    // continue its numbering exactly as the two statements this write replaces
    // spelled them. The id is the one that read filtered on, so no parse stands
    // between the two: PostgreSQL widens the narrower id column for the
    // comparison, and an id past the column's range matches no row.
    let mut binds = Fragment::new(String::new());
    let id = binds.bind(Value::from(entity_id));
    let set = set_columns
        .iter()
        .zip(values)
        .map(|(column, value)| format!("{column} = {}", binds.bind(value)))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("UPDATE {table} SET {set} WHERE id = {id}");
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            binds.values().to_vec(),
        ))
        .await?;
    let target = audit::Target::from(kind).audit_target(entity_id);
    audit::record(
        &transaction,
        AuditRecord {
            caller,
            ip,
            action,
            repo: Some(&repo),
            target: Some(&target),
            outcome: AuditOutcome::Ok,
            detail: None,
            at: now,
        },
    )
    .await?;
    let Some(row) = entity_row(&transaction, kind, entity_id, settings).await? else {
        transaction.commit().await?;
        return Ok(None);
    };
    let out = match entity_out(&row, kind, settings)? {
        EntityOut::Test(test) => DecisionOut::Test(test),
        EntityOut::Job(job) => DecisionOut::Job(job),
    };
    transaction.commit().await?;
    Ok(Some(out))
}

/// Clears every decision of one kind whose human-set expiry has passed, all in
/// this round, and answers the rows it cleared.
///
/// This is the one decision lapse, the counterpart of [`set_decision`]: each
/// decision states its own clear, so a quarantine runs the Test's always-run
/// `UPDATE ... RETURNING` and an acknowledgement the guarded per-table probe over
/// both scored tables. Both answer the same [`ExpiredDecision`] row, so one caller
/// logs and counts either decision without naming a table or a column.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "clear expired decisions", skip_all, fields(db.operation.name = "clear expired decisions"))]
pub async fn clear_expired(
    db: &impl ConnectionTrait,
    which: DecisionKind,
    now: DateTimeWithTimeZone,
) -> Result<Vec<ExpiredDecision>, DbError> {
    match which {
        DecisionKind::Quarantine => crate::quarantine::clear_expired_quarantines(db, now).await,
        DecisionKind::Acknowledge => {
            crate::acknowledge::clear_expired_acknowledgements(db, now).await
        }
    }
}

/// The parts of a request body the one conversion reads.
///
/// A body states the flag that decides the variant and the values that belong
/// to it. The trait is what lets one function take either body; which values the
/// decision of that body requires is stated by the [`Decision`] variant, so a
/// body can never hand a write values its decision cannot carry.
pub trait DecisionBody {
    /// Which decision a body of this kind describes.
    fn kind(&self) -> DecisionKind;

    /// Whether the human set the decision rather than withdrew it.
    fn is_set(&self) -> bool;

    /// Why the human made the decision, when they said. Takes the body because
    /// the decision owns the text.
    fn reason(self) -> Option<String>;

    /// How many days the decision lasts, when the body named a day count. A
    /// decision that requires one says so in its own [`Decision`] variant.
    fn expires_in_days(&self) -> Option<i64>;
}

impl DecisionBody for QuarantineIn {
    fn kind(&self) -> DecisionKind {
        DecisionKind::Quarantine
    }

    fn is_set(&self) -> bool {
        self.quarantined
    }

    fn reason(self) -> Option<String> {
        self.reason
    }

    /// The quarantine expiry, which a body may leave out: the reader keeps
    /// `expires_in_days` optional, so a quarantine can be open-ended.
    fn expires_in_days(&self) -> Option<i64> {
        self.expires_in_days
    }
}

/// The day count a setting acknowledgement stores.
///
/// # Panics
///
/// Only when an acknowledged body carries no day count. The body reader requires
/// `days` on an acknowledgement, so a missing one is a reader bug, never a body
/// a client can send.
#[expect(
    clippy::expect_used,
    reason = "the body reader requires a day count on an acknowledgement, so \
              a missing one is a reader bug, never a body a client can send"
)]
fn acknowledged_days(days: Option<i64>) -> i64 {
    days.expect("an acknowledged body carries a day count")
}

impl DecisionBody for AcknowledgeIn {
    fn kind(&self) -> DecisionKind {
        DecisionKind::Acknowledge
    }

    fn is_set(&self) -> bool {
        self.acknowledged
    }

    fn reason(self) -> Option<String> {
        self.reason
    }

    /// The day count an acknowledged body carries, and none for a withdrawal,
    /// which names none. A body that leaves the count out despite acknowledging
    /// answers `None` here like any other missing value: [`decision`] is where
    /// that reader bug is refused, rather than a count invented for it.
    fn expires_in_days(&self) -> Option<i64> {
        self.acknowledged.then_some(self.days).flatten()
    }
}

/// Turns either request body into the decision it describes.
///
/// The body states a flag and the values that belong to it; the write takes the
/// decision they describe, so it never sees a flag. An un-set body answers
/// [`Decision::Clear`] whatever values it still carries, so a stale reason or day
/// count never reaches a write. Each setting variant takes the values its own
/// decision requires, which is why an acknowledgement reaches the write with its
/// day count and never without one.
///
/// # Panics
///
/// Only when an acknowledged body carries no day count, which the body reader
/// (`AcknowledgeIn::from_value`, reached through `ApiJson`) already requires:
/// only a hand-built body that skips the reader can get here, so this is a
/// reader bug and never a body a client can send. `acknowledged_days` above
/// holds the `expect` that refuses to invent a day count for one.
#[must_use]
pub fn decision(body: impl DecisionBody) -> Decision {
    let kind = body.kind();
    if body.is_set() {
        let days = body.expires_in_days();
        let reason = body.reason();
        Decision::set(kind, reason, days)
    } else {
        Decision::Clear { kind }
    }
}

#[cfg(test)]
mod tests {
    //! What the one write's two sources agree on, without a database: the
    //! descriptor states one column for every value a decision of that kind
    //! stores, which is what lets the write join them positionally, a setting
    //! acknowledgement stores the expiry its day count names, and the expiry
    //! mechanism every consumer asks the interface for names the very columns the
    //! descriptor states.

    use super::{Decision, DecisionKind, Expiry, columns};
    use chrono::{DateTime, Duration};
    use flakeradar_core::model::EntityKind;
    use sea_orm::Value;
    use sea_orm::entity::prelude::DateTimeWithTimeZone;

    /// The instant a stored expiry is measured from.
    fn at() -> DateTimeWithTimeZone {
        DateTime::parse_from_rfc3339("2026-10-20T09:00:00Z").expect("a fixed instant")
    }

    /// Every decision of either kind, set or cleared, that a body could produce.
    fn decisions() -> [Decision; 6] {
        [
            Decision::SetQuarantine {
                reason: Some("owned".to_owned()),
                expires_in_days: Some(7),
            },
            Decision::SetQuarantine {
                reason: None,
                expires_in_days: None,
            },
            Decision::SetAcknowledge {
                reason: Some("owned".to_owned()),
                days: 7,
            },
            Decision::SetAcknowledge {
                reason: None,
                days: 1,
            },
            Decision::Clear {
                kind: DecisionKind::Quarantine,
            },
            Decision::Clear {
                kind: DecisionKind::Acknowledge,
            },
        ]
    }

    /// Every pairing whose columns the descriptor states, set or cleared, answers
    /// exactly one value per stated column; the one it states none for is the Job
    /// plus a quarantine, which the write refuses.
    #[test]
    fn every_stated_column_set_holds_one_value_per_column() {
        for kind in [EntityKind::Test, EntityKind::Job] {
            for decision in decisions() {
                let which = decision.kind();
                let Some(stated) = columns(kind, which) else {
                    assert_eq!(
                        which,
                        DecisionKind::Quarantine,
                        "only a quarantine goes unstated"
                    );
                    continue;
                };
                assert_eq!(
                    stated.len(),
                    decision.values(at()).len(),
                    "{which:?} on {kind:?} stores one value per stated column"
                );
            }
        }
    }

    /// Each decision names itself with the word the entity descriptor and a
    /// refusal spell it with, whichever of the two a body carries.
    #[test]
    fn each_decision_names_itself_for_the_descriptor_and_the_refusal() {
        assert_eq!(DecisionKind::Quarantine.as_str(), "quarantine");
        assert_eq!(DecisionKind::Acknowledge.as_str(), "acknowledge");
    }

    /// The interface states how each expiry takes effect: an acknowledgement is
    /// compared against its stored instant when a row is read, while a quarantine
    /// is the one stored boolean a read asks, whose instant maintenance clears.
    #[test]
    fn each_decision_states_how_its_expiry_takes_effect() {
        assert_eq!(
            DecisionKind::Acknowledge.expiry(),
            Expiry::AtRead {
                instant: "acknowledged_until",
            },
            "an acknowledgement is judged when a row is read, against its stored instant"
        );
        assert_eq!(
            DecisionKind::Quarantine.expiry(),
            Expiry::ByMaintenance {
                flag: "quarantined",
                instant: "quarantine_expires_at",
            },
            "a quarantine is the stored boolean a read asks, cleared by maintenance"
        );
        // What each consumer asks, then, is stated rather than guessed.
        assert_eq!(
            DecisionKind::Acknowledge.expiry().read_column(),
            "acknowledged_until",
            "a read of an acknowledgement compares the instant itself"
        );
        assert_eq!(
            DecisionKind::Quarantine.expiry().read_column(),
            "quarantined",
            "a read of a quarantine asks the boolean, never the date it leaves behind"
        );
        assert_eq!(
            DecisionKind::Quarantine.expiry().instant_column(),
            "quarantine_expires_at",
            "the instant maintenance clears is the one a reader may still list"
        );
    }

    /// The columns the interface states for each mechanism are the ones the entity
    /// descriptor states for that decision, so a clause or a filter built from the
    /// mechanism names a column that exists on the row.
    #[test]
    fn the_stated_mechanism_names_the_descriptor_own_columns() {
        let quarantine = columns(EntityKind::Test, DecisionKind::Quarantine)
            .expect("a Test states the columns its quarantine stores");
        let expiry = DecisionKind::Quarantine.expiry();
        assert!(
            quarantine.contains(&expiry.read_column()),
            "the quarantine mechanism names the flag a read asks among the four columns the Test \
             states: {expiry:?} against {quarantine:?}"
        );
        assert!(
            quarantine.contains(&expiry.instant_column()),
            "the quarantine mechanism names the instant maintenance clears among the four columns \
             the Test states: {expiry:?} against {quarantine:?}"
        );

        for kind in [EntityKind::Test, EntityKind::Job] {
            let acknowledge = columns(kind, DecisionKind::Acknowledge)
                .expect("both scored tables state the acknowledge pair");
            let expiry = DecisionKind::Acknowledge.expiry();
            assert!(
                acknowledge.contains(&expiry.read_column()),
                "the acknowledgement mechanism names the column a read compares among the ones the \
                 {kind:?} descriptor states: {expiry:?} against {acknowledge:?}"
            );
            assert!(
                acknowledge.contains(&expiry.instant_column()),
                "the acknowledgement mechanism names the stored instant among the ones the {kind:?} \
                 descriptor states: {expiry:?} against {acknowledge:?}"
            );
        }
    }

    /// The pairing this type used to allow — an acknowledgement that stored a
    /// reason beside a null expiry — has no spelling: a setting acknowledgement
    /// names its day count, so the expiry it stores is computed from that count,
    /// with a reason or without one.
    #[test]
    fn a_setting_acknowledge_stores_an_expiry_with_or_without_a_reason() {
        let expected = Value::from(Some(at() + Duration::days(7)));
        for reason in [None, Some("owned".to_owned())] {
            let values = Decision::SetAcknowledge { reason, days: 7 }.values(at());
            assert_eq!(values.len(), 2, "an acknowledgement stores its pair");
            assert_eq!(
                values.first(),
                Some(&expected),
                "the acknowledgement expiry, stored first, comes from its day count"
            );
        }
    }
}
