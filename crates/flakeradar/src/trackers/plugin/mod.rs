//! The HTTP plugin Tracker kind and its versioned contract.
//!
//! The contract is `/v1` JSON over HTTP with RFC 9457 errors. [`PluginApi`]
//! carries the requests, [`check_plugin`] runs the contract check, and the
//! Tracker adapter in this module maps the results to the shared interface.

// Rust guideline compliant 2026-07-21

mod client;

pub use client::{
    CONTRACT_MAX_BODY_CHARS, CONTRACT_MAX_STATE_BATCH, CONTRACT_VERSION, CheckReport, PluginApi,
    PluginCloseReason, PluginDescription, PluginIssue, PluginState, PluginStateOutcome,
    PluginStateResult, StateQuery, check_plugin, valid_destination, validate_plugin_url,
};
