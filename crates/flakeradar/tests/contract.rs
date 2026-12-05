//! The published contracts, each compared whole with a committed snapshot.
//!
//! The `OpenAPI` document, the MCP `initialize` answer and the MCP `tools/list`
//! answer are what outside clients are built against, so a changed path, field,
//! type, description or instruction shows up as a diff of a snapshot file. The
//! `OpenAPI` snapshot is `frontend/openapi.json`, which the dashboard's wire
//! shapes are checked against; the MCP snapshots are under `tests/fixtures/`.
//! The release version is replaced by a placeholder, so a version bump changes
//! no snapshot.
//!
//! After an intended change, rewrite the snapshots with
//! `FLAKERADAR_RECORD_SNAPSHOTS=1` and review the diff.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test that cannot build its request or read its snapshot has failed"
)]

use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use flakeradar_test_support::{MCP_PROTOCOL, TestDb, app, assert_snapshot, mcp_call};
use serde_json::{Value, json};

/// What a snapshot holds where the live answer holds the release version.
const VERSION_PLACEHOLDER: &str = "<version>";

/// The token the MCP requests present.
const TOKEN: &str = "contract-test-token";

/// The path of `relative`, which is relative to this crate's directory.
fn crate_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// Replaces the release version at `pointer`, after checking it is this build's.
fn hide_version(document: &mut Value, pointer: &str) {
    let version = document
        .pointer_mut(pointer)
        .unwrap_or_else(|| panic!("the answer has no {pointer}"));
    assert_eq!(*version, env!("CARGO_PKG_VERSION"), "{pointer}");
    *version = Value::from(VERSION_PLACEHOLDER);
}

/// The JSON-RPC `result` the MCP server answers to `method`.
async fn mcp_result(method: &str, params: Value) -> Value {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[("FLAKERADAR_API_TOKEN", TOKEN)]);
    let reply = mcp_call(&app, TOKEN, method, None, params).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    reply
        .json()
        .get("result")
        .cloned()
        .unwrap_or_else(|| panic!("{method} answered no result: {}", reply.text()))
}

#[test]
fn the_openapi_document_matches_its_snapshot() {
    let mut document =
        serde_json::to_value(flakeradar::docs::document()).expect("the document serializes");
    hide_version(&mut document, "/info/version");
    assert_snapshot(&crate_path("../../frontend/openapi.json"), &document);
}

#[tokio::test]
async fn the_mcp_initialize_answer_matches_its_snapshot() {
    let mut result = mcp_result(
        "initialize",
        json!({
            "protocolVersion": MCP_PROTOCOL,
            "capabilities": {},
            "clientInfo": {"name": "contract", "version": "0"},
        }),
    )
    .await;
    hide_version(&mut result, "/serverInfo/version");
    assert_snapshot(&crate_path("tests/fixtures/mcp-initialize.json"), &result);
}

/// The `instructions` an agent reads after the handshake is the text in
/// `INSTRUCTIONS` and the text recorded in
/// `tests/fixtures/mcp-initialize.json`, which the snapshot test compares the
/// whole answer against.
#[tokio::test]
async fn the_instructions_are_the_recorded_text() {
    let result = mcp_result(
        "initialize",
        json!({
            "protocolVersion": MCP_PROTOCOL,
            "capabilities": {},
            "clientInfo": {"name": "contract", "version": "0"},
        }),
    )
    .await;
    assert_eq!(
        result["instructions"],
        Value::from(flakeradar::mcp::INSTRUCTIONS)
    );

    let recorded = crate_path("tests/fixtures/mcp-initialize.json");
    let recorded: Value =
        serde_json::from_slice(&std::fs::read(&recorded).expect("the snapshot is readable"))
            .expect("the snapshot is JSON");
    assert_eq!(result["instructions"], recorded["instructions"]);
}

#[tokio::test]
async fn the_mcp_tools_list_matches_its_snapshot() {
    let result = mcp_result("tools/list", json!({})).await;
    assert_snapshot(&crate_path("tests/fixtures/mcp-tools-list.json"), &result);
}
