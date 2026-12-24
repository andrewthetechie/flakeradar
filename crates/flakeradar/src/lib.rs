//! FlakeRadar server: the Axum routes, the MCP server, the background workers,
//! the GitHub and webhook clients, and the embedded frontend.
//!
//! The library holds everything the binary runs, so the routes and workers are
//! reachable from integration tests without starting a process.
//! [`app::build_app`] assembles the router over a [`flakeradar_db::connect()`]
//! pool and an [`app::AppState`]; [`server::Server`] adds the migration, the
//! socket and the shutdown, and [`settings::Settings`] is the configuration both
//! run with.

// Rust guideline compliant 2026-07-21

// cargo-llvm-cov sets `coverage_nightly` on nightly, where the `coverage`
// attribute is still experimental. `telemetry::init_tracing` is the only item
// that carries one.
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(
    test,
    expect(
        clippy::expect_used,
        clippy::panic,
        reason = "a unit test fails loudly when the rule under test is wrong"
    )
)]

use std::pin::Pin;

pub mod app;
pub mod args;
pub mod assets;
pub mod caller;
pub mod captcha;
pub mod cli;
pub mod digest;
pub mod docs;
pub mod error;
pub mod extract;
pub mod gate;
pub mod login_guard;
pub mod mcp;
pub mod middleware;
pub mod multipart;
pub mod oauth;
pub mod oidc;
pub mod open;
pub mod password;
pub mod password_gate;
pub mod queue;
mod refusals;
pub mod routes;
pub mod sealed;
pub mod server;
pub mod settings;
pub mod signin;
mod telemetry;
pub mod totp;
pub mod totp_key;
pub mod tracker_worker;
pub mod trackers;
pub mod webhook_sender;
pub mod webhooks;
pub mod worker;

#[doc(inline)]
pub use telemetry::init_tracing;

/// A boxed, `Send` future: what this crate's trait seams answer with.
///
/// The seams are traits, so their methods cannot be `async`; each builds its
/// future with `Box::pin` instead. One alias serves all of them, so a signature
/// states its output — `BoxFuture<'_, Result<(), DbError>>` — rather than
/// sending the reader to a second name for the same type.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
