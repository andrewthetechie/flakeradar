//! Test databases and factories for FlakeRadar.
//!
//! Only a `[dev-dependencies]` entry in another crate may use this crate, so no
//! test helper can reach a release binary. It gives each test a private
//! PostgreSQL database and builds the rows a test needs.
//!
//! [`ensure_postgres`] finds a server: `FLAKERADAR_TEST_DATABASE_URL` when it is
//! set, otherwise one reused Docker container. [`TestDb`] then clones a
//! migrated template database per test, and [`make_project`] and the other
//! builders write rows with the documented defaults. [`Collector`] stands in for
//! the collector that telemetry is exported to. [`block_on_db`] is for the
//! one place a test needs its database from synchronous code, inside a stub
//! server's answer.

// Rust guideline compliant 2026-07-21

#![cfg_attr(
    test,
    expect(
        clippy::expect_used,
        reason = "a unit test fails loudly when the rule under test is wrong"
    )
)]

mod app;
mod caller;
mod clock;
mod collector;
mod db;
mod doubles;
mod error;
mod factories;
mod junit;
mod links;
mod mcp;
mod monotonic;
mod oidc;
mod postgres;
mod snapshot;
mod telemetry;
mod wait;

#[doc(inline)]
pub use app::{
    MemoryAssets, Reply, Unanswered, app, app_serving, app_with, get, post, request,
    request_with_headers, send, settings,
};
#[doc(inline)]
pub use caller::{SignedIn, TEST_PASSWORD, sign_in};
#[doc(inline)]
pub use clock::{FixedClock, SteppedClock, system_clock};
#[doc(inline)]
pub use collector::{
    Attributes, Behavior, Collector, ReceivedLog, ReceivedPoint, ReceivedRequest, ReceivedSpan,
};
#[doc(inline)]
pub use db::{TestDb, block_on_db, unavailable_pool};
#[doc(inline)]
pub use doubles::{
    CapturedLog, CountingLock, CountingPruner, FailingLock, FailingOnceProcessor,
    FailingUnlockLock, GateWaiter, ManualMonotonic, RecordingTask, RecordingWaiter,
    ScriptedProcessor, SharedWriter, StopProbe, database_name, end_session, lock_holder,
    lock_holder_pid, lock_is_free, set_connections_allowed, terminate_lock_session,
};
#[doc(inline)]
pub use error::TestError;
#[doc(inline)]
pub use factories::{
    FIXTURE_INSTANT, JobBuilder, JobExecutionBuilder, JobScoreBuilder, PipelineBuilder,
    ProjectBuilder, ReportBuilder, RunBuilder, TEST_KEY, TestCaseBuilder, TestExecutionBuilder,
    TestScoreBuilder, TrackerBuilder, make_execution, make_job, make_job_execution, make_job_score,
    make_pipeline, make_project, make_report, make_run, make_test_case, make_test_score,
    make_tracker,
};
#[doc(inline)]
pub use junit::make_junit;
#[doc(inline)]
pub use links::{
    IssueLink, Stamp, clear_note, ensure_test_default_tracker, link_of, link_table, stamp,
    stamp_link, stamp_note,
};
#[doc(inline)]
pub use mcp::{
    MCP_CHALLENGE, MCP_PASSWORD, MCP_PROTOCOL, MCP_PUBLIC_URL, MCP_REDIRECT_URI, MCP_VERIFIER,
    McpSignIn, mcp_call, mcp_meta, mcp_post, mcp_sign_in,
};
#[doc(inline)]
pub use monotonic::ScriptedMonotonic;
#[doc(inline)]
pub use oidc::{
    MOCK_CLIENT_ID, MOCK_CLIENT_SECRET, MockProvider, MockProviderConfig, MockTokenAlgorithm,
};
#[doc(inline)]
pub use postgres::ensure_postgres;
#[doc(inline)]
pub use snapshot::{RECORD_VARIABLE, assert_snapshot};
#[doc(inline)]
pub use telemetry::{TestTelemetry, flushed, telemetry};
#[doc(inline)]
pub use wait::{WAIT_DEADLINE, WAIT_INTERVAL, dropped, queued, until_finished, wait_until, within};
