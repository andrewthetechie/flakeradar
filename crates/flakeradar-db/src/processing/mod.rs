//! The Report processor: one pending Report becomes a Run or Job executions,
//! and Tests and Jobs are rescored.
//!
//! Scoring depends on the order Executions ran in, so one Report is processed at
//! a time, and every bulk statement keeps a shape whose row order is the report's
//! own: a rewritten statement that reordered rows would move served scores.

// Rust guideline compliant 2026-07-21

mod events;
mod history;
mod intake;
mod rescore;

#[doc(inline)]
pub use history::DayCounts;
#[doc(inline)]
pub use intake::{
    ERROR_MAX, ProcessAttempt, ProcessOutcome, ProcessingSettings, ProcessingTrace,
    claim_next_report, process_next, process_next_attempt,
};
#[doc(inline)]
pub use rescore::{JobHistory, job_history, rescore};
