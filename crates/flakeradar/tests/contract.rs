//! The published contracts, each compared whole with a committed snapshot.
//!
//! The `OpenAPI` document, the MCP `initialize` answer and the MCP `tools/list`
//! answer are what outside clients are built against, so a changed path, field,
//! type, description or instruction shows up as a diff of a file under
//! `tests/fixtures/`. The release version is replaced by a placeholder, so a
//! version bump changes no snapshot.
//!
//! After an intended change, rewrite the snapshots with
//! `FLAKERADAR_RECORD_SNAPSHOTS=1` and review the diff.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test that cannot build its request or read its snapshot has failed"
)]

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use flakeradar_test_support::{TestDb, app, send};
use serde_json::{Value, json};

/// Set to exactly `1`, a test writes its snapshot instead of reading it.
const RECORD_VARIABLE: &str = "FLAKERADAR_RECORD_SNAPSHOTS";

/// What a snapshot holds where the live answer holds the release version.
const VERSION_PLACEHOLDER: &str = "<version>";

/// The token the MCP requests present.
const TOKEN: &str = "contract-test-token";

/// The protocol version the MCP requests declare.
const PROTOCOL_VERSION: &str = "2026-07-28";

/// Replaces the release version at `pointer`, after checking it is this build's.
fn hide_version(document: &mut Value, pointer: &str) {
    let version = document
        .pointer_mut(pointer)
        .unwrap_or_else(|| panic!("the answer has no {pointer}"));
    assert_eq!(*version, env!("CARGO_PKG_VERSION"), "{pointer}");
    *version = Value::from(VERSION_PLACEHOLDER);
}

/// Compares `actual` with the snapshot `name`, or writes it when recording.
fn assert_matches_snapshot(name: &str, actual: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    if std::env::var(RECORD_VARIABLE).is_ok_and(|value| value == "1") {
        std::fs::write(&path, format!("{actual:#}\n"))
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
        return;
    }
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let expected: Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
    assert!(
        *actual == expected,
        "{} no longer matches. Rewrite it with {RECORD_VARIABLE}=1 and review the diff. \
         The server answers:\n{actual:#}",
        path.display()
    );
}

/// The JSON-RPC `result` the MCP server answers to `method`.
async fn mcp_result(method: &str, mut params: Value) -> Value {
    let db = TestDb::new().await.expect("a test database is available");
    let app = app(&db, &[("FLAKERADAR_API_TOKEN", TOKEN)]);
    params
        .as_object_mut()
        .expect("the parameters are an object")
        .insert(
            "_meta".to_owned(),
            json!({
                "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {},
            }),
        );
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let request = Request::builder()
        .method("POST")
        .uri("/mcp/")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .header("mcp-method", method)
        .body(Body::from(body.to_string()))
        .expect("the request builds");
    let reply = send(&app, request).await;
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
    assert_matches_snapshot("openapi.json", &document);
}

#[tokio::test]
async fn the_mcp_initialize_answer_matches_its_snapshot() {
    let mut result = mcp_result(
        "initialize",
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "contract", "version": "0"},
        }),
    )
    .await;
    hide_version(&mut result, "/serverInfo/version");
    assert_matches_snapshot("mcp-initialize.json", &result);
}

#[tokio::test]
async fn the_mcp_tools_list_matches_its_snapshot() {
    let result = mcp_result("tools/list", json!({})).await;
    assert_matches_snapshot("mcp-tools-list.json", &result);
}
