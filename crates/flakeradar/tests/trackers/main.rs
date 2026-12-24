//! The Tracker issue automation: filing, the filing gate, the sync and the notes.
//!
//! Every Tracker call goes to a stub server, so a test asserts the request it made
//! — method, path, body, headers — and never that a function was called.
//!
//! One module per file of `flakeradar::trackers`: `client`, `policy`, `bodies`,
//! `filing`, `sync` and `notes`, plus `hook` for the `ReportWorker` hook that
//! composes filing and noting, and `support` for the fixtures they share.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a stub or an answer does not behave"
)]

mod adapter;
mod batch;
mod batches;
mod bodies;
mod client;
mod filing;
mod gitlab;
mod gitlab_real;
mod hook;
mod notes;
mod plugin;
mod policy;
mod shared;
mod support;
mod sync;
