//! Shared Tracker verdicts and the one action table every batch reads.

// Rust guideline compliant 2026-07-21

use std::collections::{BTreeMap, BTreeSet};

/// What the Tracker said, as one verdict every operation reads the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The 2xx the call asked for.
    Accepted,
    /// The Tracker is throttling: a `429`, or a `403` that rides a rate limit.
    RateLimited,
    /// `401`: bad credentials.
    Unauthorized,
    /// A `403` that is not a rate limit: permission, or issues disabled.
    RepoDenied,
    /// `404`.
    NotFound,
    /// `410`.
    Gone,
    /// Any other answer.
    Other,
    /// No answer at all.
    ///
    /// [`Answer::classify`](crate::trackers::github::Answer::classify) never returns
    /// this: a caller turns a [`TransportError`](crate::trackers::TransportError)
    /// into it, so a batch's policy covers it too.
    Unreachable,
}

/// One of the Tracker operations a verdict is judged for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Creating an issue for a Test or a Job.
    File,
    /// Reading one linked issue's state in the sync.
    Sync,
    /// Commenting that a fix appears to hold.
    Note,
    /// Closing the issue that comment landed on.
    CloseNote,
    /// Commenting on and closing the issues an admin delete stranded.
    CloseDeleted,
    /// Reopening an issue whose completed close the filer is re-filing.
    Reopen,
}

/// What one operation does when the Tracker answers with one verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Act on the answer: file the issue, or read the issue's state.
    Use,
    /// The issue itself is gone: clear the link and re-arm filing.
    Rearm,
    /// Cost this row only, and go on with the next.
    SkipRow,
    /// Skip this row's Repo for the rest of the batch.
    SkipRepo,
    /// End the batch.
    Stop,
}

/// Why a batch ended before its last row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchStop {
    /// The Tracker is throttling, which ends every batch.
    RateLimited,
    /// Nothing answered, so the rest of the batch is not worth trying.
    Unreachable,
    /// The leader lost leadership, so the batch gave up.
    Stopped,
    /// A filed issue's number could not be stored, so the batch ended with it open.
    StoreFailed,
}

/// What one batch did, as a value a caller can assert on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchReport {
    /// The entity ids the batch stored a link for.
    pub linked: BTreeSet<i32>,
    /// The Repos the batch skipped for the rest of its run.
    pub skipped: BTreeSet<String>,
    /// Why the batch ended before its last row, when it did.
    pub stopped: Option<BatchStop>,
}

impl BatchReport {
    /// Logs this batch's summary once, at the edge that owns it.
    pub(crate) fn log(&self, operation: Operation, tracker: Option<&str>) {
        tracing::info!(
            name: "tracker.batch.finished",
            operation = ?operation,
            tracker = tracker.unwrap_or("all"),
            linked = self.linked.len(),
            skipped_repos = self.skipped.len(),
            stopped = ?self.stopped,
            "Tracker batch finished"
        );
    }
}

/// What the post-delete close did, as a value a caller can assert on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovalReport {
    /// The issue numbers whose comment landed and which were then closed.
    pub closed: BTreeSet<i32>,
    /// The issue numbers nothing was closed for, with the Tracker's answer.
    ///
    /// A [`Verdict::NotFound`] or [`Verdict::Gone`] here is the issue already
    /// being gone, which is the outcome this batch wanted; anything else left the
    /// issue open.
    pub refused: BTreeMap<i32, Verdict>,
    /// Why the batch ended before its last number, when it did.
    pub stopped: Option<BatchStop>,
}

impl RemovalReport {
    /// Logs this batch's summary once, at the edge that owns it.
    pub(crate) fn log(&self, tracker: &str) {
        tracing::info!(
            name: "tracker.batch.finished",
            operation = ?Operation::CloseDeleted,
            tracker,
            closed = self.closed.len(),
            refused = self.refused.len(),
            stopped = ?self.stopped,
            "Tracker batch finished"
        );
    }
}

/// What every operation does with every verdict: the module's one status policy.
///
/// A row is an operation and a column a verdict, and every cell is what the
/// reference does with that pair:
///
/// | verdict | `File` | `Sync` | `Note` | `CloseNote` | `CloseDeleted` | `Reopen` |
/// |---|---|---|---|---|---|---|
/// | `Accepted` | use | use | use | use | use | use |
/// | `RateLimited` | stop | stop | stop | stop | stop | stop |
/// | `Unauthorized` | skip Repo | skip Repo | skip row | skip row | skip row | skip Repo |
/// | `RepoDenied` | skip Repo | skip Repo | skip Repo | skip Repo | skip row | skip Repo |
/// | `NotFound` | skip Repo | re-arm | skip Repo | skip Repo | skip row | re-arm |
/// | `Gone` | skip Repo | skip Repo | skip Repo | skip Repo | skip row | re-arm |
/// | `Other` | skip row | skip row | skip row | skip row | skip row | skip row |
/// | `Unreachable` | stop | stop | stop | stop | skip row | stop |
///
/// Four cells break the pattern, each for the operation's own reason:
/// a `404` in the sync is the issue itself being gone, so the link re-arms rather
/// than the Repo being skipped; a `401` is a per-item failure on the note paths,
/// because bad credentials are not Repo-wide there; a `404` or `410` on a reopen
/// is the issue being gone, so the link re-arms and the filer files fresh; and
/// the post-delete close has no Repo-skip cell at all, because it works through
/// one Repo's numbers and skipping the Repo would end the batch.
#[must_use]
pub fn action(operation: Operation, verdict: Verdict) -> Action {
    use Action::{Rearm, SkipRepo, SkipRow, Stop, Use};
    use Operation::{CloseDeleted, CloseNote, File, Note, Reopen, Sync};
    use Verdict::{
        Accepted, Gone, NotFound, Other, RateLimited, RepoDenied, Unauthorized, Unreachable,
    };
    match operation {
        File => match verdict {
            Accepted => Use,
            RateLimited | Unreachable => Stop,
            Unauthorized | RepoDenied | NotFound | Gone => SkipRepo,
            Other => SkipRow,
        },
        Sync => match verdict {
            Accepted => Use,
            NotFound => Rearm,
            RateLimited | Unreachable => Stop,
            Unauthorized | RepoDenied | Gone => SkipRepo,
            Other => SkipRow,
        },
        Note | CloseNote => match verdict {
            Accepted => Use,
            RateLimited | Unreachable => Stop,
            RepoDenied | NotFound | Gone => SkipRepo,
            Unauthorized | Other => SkipRow,
        },
        CloseDeleted => match verdict {
            Accepted => Use,
            RateLimited => Stop,
            Unauthorized | RepoDenied | NotFound | Gone | Other | Unreachable => SkipRow,
        },
        Reopen => match verdict {
            Accepted => Use,
            RateLimited | Unreachable => Stop,
            NotFound | Gone => Rearm,
            Unauthorized | RepoDenied => SkipRepo,
            Other => SkipRow,
        },
    }
}

/// Why a verdict ends a batch.
pub(crate) fn batch_stop(verdict: Verdict) -> BatchStop {
    if verdict == Verdict::Unreachable {
        BatchStop::Unreachable
    } else {
        BatchStop::RateLimited
    }
}

#[cfg(kani)]
mod proofs;
