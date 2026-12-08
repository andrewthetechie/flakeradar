//! The decision one human makes about one row, shared by the two bodies that
//! carry it: what they decided, and the reason and day count they gave.
//!
//! [`decision`] turns either request body into one [`Decision`], so a write sees
//! the decision and never the flag the body stated beside it. A [`DecisionKind`]
//! is the key a write picks its columns by: a quarantine owns four Test columns,
//! an acknowledgement two columns on each scored table.
//!
//! Which body must carry a day count stays each body's own reader rule: an
//! acknowledgement always does, a quarantine may carry none. That rule lives in
//! the [`DecisionBody`] implementation, beside the reader it backs up, never in a
//! route.

// Rust guideline compliant 2026-07-21

use flakeradar_core::dto::{AcknowledgeIn, QuarantineIn};

/// Which of a human's two decisions a value carries: whose columns the write
/// stores it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    /// The Test-only quarantine decision.
    Quarantine,
    /// The Test and Job acknowledgement decision.
    Acknowledge,
}

/// One human's decision about one row: set with a reason and an expiry, or
/// cleared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Store the reason and, when the body named one, the expiry.
    Set {
        /// Which decision the human made.
        kind: DecisionKind,
        /// Why the human made it.
        reason: Option<String>,
        /// How many days it lasts, when the body named a day count.
        expires_in_days: Option<i64>,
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
            Self::Set { kind, .. } | Self::Clear { kind } => *kind,
        }
    }
}

/// The parts of a request body the one conversion reads.
///
/// A body states the flag that decides the variant and the values that belong
/// to it. The trait is what lets one function take either body while each one's
/// day-count rule stays the reader rule of that body.
pub trait DecisionBody {
    /// Which decision a body of this kind describes.
    fn kind(&self) -> DecisionKind;

    /// Whether the human set the decision rather than withdrew it.
    fn is_set(&self) -> bool;

    /// Why the human made the decision, when they said. Takes the body because
    /// the decision owns the text.
    fn reason(self) -> Option<String>;

    /// How many days the decision lasts, when the body named a day count.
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

/// The day count an acknowledged body carries.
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
fn acknowledged_days(body: &AcknowledgeIn) -> i64 {
    body.days.expect("an acknowledged body carries a day count")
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

    /// The acknowledgement's day count, read only from an acknowledgement: a
    /// withdrawal carries none, and none is invented for it.
    ///
    /// # Panics
    ///
    /// Only when an acknowledged body carries no day count, which its reader has
    /// already required: the rule of `acknowledged_days` above.
    fn expires_in_days(&self) -> Option<i64> {
        self.acknowledged.then(|| acknowledged_days(self))
    }
}

/// Turns either request body into the decision it describes.
///
/// The body states a flag and the values that belong to it; the write takes the
/// decision they describe, so it never sees a flag. An un-set body answers
/// [`Decision::Clear`] whatever values it still carries, so a stale reason or day
/// count never reaches a write.
#[must_use]
pub fn decision(body: impl DecisionBody) -> Decision {
    let kind = body.kind();
    if body.is_set() {
        let expires_in_days = body.expires_in_days();
        Decision::Set {
            kind,
            reason: body.reason(),
            expires_in_days,
        }
    } else {
        Decision::Clear { kind }
    }
}
