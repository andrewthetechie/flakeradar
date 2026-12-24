//! Pure logic and shared DTOs for FlakeRadar.
//!
//! The crate holds the request and response DTOs that the database layer, the
//! HTTP server and the MCP server share, plus the scoring, parsing and
//! classification logic that needs neither a database nor a network. It depends
//! on no ORM, no web framework and no HTTP client, so every rule in it is
//! testable with plain values.

// Rust guideline compliant 2026-07-21

#![cfg_attr(
    test,
    expect(
        clippy::expect_used,
        reason = "a unit test fails loudly when the rule under test is wrong"
    )
)]

pub mod account;
pub mod auth;
pub mod classify;
pub mod decision;
pub mod defaults;
pub mod digest;
pub mod dto;
pub(crate) mod encodings;
pub mod execution;
pub mod federated;
pub mod group_mapping;
pub mod helpers;
pub mod identity;
pub mod issue_link;
pub mod lax;
pub mod limits;
pub mod model;
pub mod notify;
pub mod oauth;
pub mod parsing;
pub mod scoring;
pub mod text;
pub mod tracker;
pub mod types;
