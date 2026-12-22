//! The published contracts, each compared whole with a committed snapshot.
//!
//! The `OpenAPI` document, the MCP `initialize` answer and the MCP `tools/list`
//! answer are what outside clients are built against, so a changed path, field,
//! type, description or instruction shows up as a diff of a snapshot file. The
//! `OpenAPI` snapshot is `frontend/openapi.json`, which the dashboard's wire
//! shapes are checked against; the MCP snapshots are under `tests/fixtures/`, and
//! the `instructions` sentence alone is recorded again, for the test that reads it
//! by name, in `tests/parity/golden/mcp/05.json`. Every one of these documents is
//! written by `FLAKERADAR_RECORD_SNAPSHOTS=1`, never by hand.
//! The release version is replaced by a placeholder, so a version bump changes
//! no snapshot.
//!
//! The same documents are replayed in one pass by
//! `every_scenario_replays_identically`, which asks that each answer is given
//! twice in a row, that every recorded document has a scenario, and that no
//! allowance file exists. The recorded answers are this checkout's own, so a
//! difference cannot be waived; it can only be reviewed.
//!
//! After an intended change, rewrite the snapshots with
//! `FLAKERADAR_RECORD_SNAPSHOTS=1` and review the diff.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test that cannot build its request or read its snapshot has failed"
)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::http::StatusCode;
use flakeradar_core::auth::AccessLevel;
use flakeradar_test_support::{
    MCP_PROTOCOL, MCP_PUBLIC_URL, RECORD_VARIABLE, TestDb, app, assert_snapshot, mcp_call,
    mcp_sign_in,
};
use serde_json::{Value, json};

/// What a snapshot holds where the live answer holds the release version.
const VERSION_PLACEHOLDER: &str = "<version>";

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

/// The `initialize` params every contract request sends.
fn initialize_params() -> Value {
    json!({
        "protocolVersion": MCP_PROTOCOL,
        "capabilities": {},
        "clientInfo": {"name": "contract", "version": "0"},
    })
}

/// The JSON-RPC `result` a server built for the occasion answers to `method`.
async fn mcp_result(method: &str, params: Value) -> Value {
    let db = TestDb::new().await.expect("a test database is available");
    let (app, token) = signed_in(&db).await;
    mcp_result_from(&app, &token, method, params).await
}

/// The JSON-RPC `result` the server `app` answers to `method`.
///
/// A caller that sends several requests builds one app, and so one database,
/// once: the answers then come from one server rather than from a fresh one each
/// time, which is what a client holding a session sees.
async fn mcp_result_from(app: &Router, token: &str, method: &str, params: Value) -> Value {
    let reply = mcp_call(app, token, method, None, params).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    reply
        .json()
        .get("result")
        .cloned()
        .unwrap_or_else(|| panic!("{method} answered no result: {}", reply.text()))
}

/// An app with an MCP client signed in to it, and that client's access token.
async fn signed_in(db: &TestDb) -> (Router, String) {
    let app = app(db, &[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)]);
    let signed = mcp_sign_in(&app, db, "agent", AccessLevel::Write, &[]).await;
    (app, signed.access_token)
}

/// Whether this run rewrites the recorded documents instead of checking them.
fn recording() -> bool {
    std::env::var(RECORD_VARIABLE).as_deref() == Ok("1")
}

/// How `actual` differs from the document at `path`, or `None` when it is the
/// same answer. In a recording run the document is written instead, so this
/// scenario takes part in the record command like the snapshot tests do.
fn replay_difference(path: &Path, actual: &Value) -> Option<String> {
    if recording() {
        assert_snapshot(path, actual);
        return None;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return Some(format!("cannot read {}", path.display()));
    };
    let recorded = match serde_json::from_str::<Value>(&text) {
        Ok(recorded) => recorded,
        Err(error) => return Some(format!("{} is not JSON: {error}", path.display())),
    };
    (recorded != *actual).then(|| {
        format!(
            "{} no longer matches. Rewrite it with {RECORD_VARIABLE}=1 and review the diff",
            path.display()
        )
    })
}

/// A published contract: the answer a server gives and the document that records it.
#[derive(Clone, Copy)]
enum Scenario {
    /// The `OpenAPI` document, recorded in `frontend/openapi.json`.
    OpenApiDocument,
    /// The MCP `initialize` answer, recorded under `tests/fixtures/`.
    Initialize,
    /// The MCP `tools/list` answer, recorded under `tests/fixtures/`.
    ToolsList,
}

impl Scenario {
    /// Every published contract, in the order a client meets them.
    const ALL: [Self; 3] = [Self::OpenApiDocument, Self::Initialize, Self::ToolsList];

    /// The name this scenario goes by in a failure message.
    fn name(self) -> &'static str {
        match self {
            Self::OpenApiDocument => "the OpenAPI document",
            Self::Initialize => "the MCP initialize answer",
            Self::ToolsList => "the MCP tools/list answer",
        }
    }

    /// The committed document that records this scenario's answer.
    fn snapshot(self) -> PathBuf {
        match self {
            Self::OpenApiDocument => crate_path("../../frontend/openapi.json"),
            Self::Initialize => crate_path("tests/fixtures/mcp-initialize.json"),
            Self::ToolsList => crate_path("tests/fixtures/mcp-tools-list.json"),
        }
    }

    /// The answer `app` gives for this scenario, with the release version put
    /// back into its placeholder.
    async fn capture(self, app: &Router, token: &str) -> Value {
        match self {
            Self::OpenApiDocument => {
                let mut document = serde_json::to_value(flakeradar::docs::document())
                    .expect("the document serializes");
                hide_version(&mut document, "/info/version");
                document
            }
            Self::Initialize => {
                let mut result =
                    mcp_result_from(app, token, "initialize", initialize_params()).await;
                hide_version(&mut result, "/serverInfo/version");
                result
            }
            Self::ToolsList => mcp_result_from(app, token, "tools/list", json!({})).await,
        }
    }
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
    let mut result = mcp_result("initialize", initialize_params()).await;
    hide_version(&mut result, "/serverInfo/version");
    assert_snapshot(&crate_path("tests/fixtures/mcp-initialize.json"), &result);
}

/// The `instructions` an agent reads after the handshake is the text in
/// `INSTRUCTIONS`, the text recorded under `result.instructions` in
/// `tests/parity/golden/mcp/05.json`, and, outside a record run, the text recorded
/// in `tests/fixtures/mcp-initialize.json`, whose whole answer the snapshot test
/// compares. Both recordings are written by `FLAKERADAR_RECORD_SNAPSHOTS=1`, never
/// by hand.
#[tokio::test]
async fn the_instructions_are_the_recorded_text() {
    let result = mcp_result("initialize", initialize_params()).await;
    assert_eq!(
        result["instructions"],
        Value::from(flakeradar::mcp::INSTRUCTIONS)
    );

    // A record run rewrites the whole answer in
    // `the_mcp_initialize_answer_matches_its_snapshot`, which runs in a process of its
    // own and in no order relative to this one, so this test must not read that
    // document then: it would compare the live text with a file this same command is
    // still writing.
    if !recording() {
        let recorded = crate_path("tests/fixtures/mcp-initialize.json");
        let recorded: Value =
            serde_json::from_slice(&std::fs::read(&recorded).expect("the snapshot is readable"))
                .expect("the snapshot is JSON");
        assert_eq!(result["instructions"], recorded["instructions"]);
    }

    // The narrow recording belongs to this test alone, so it is written here and takes
    // part in the record command like every other snapshot.
    let golden = crate_path("../../tests/parity/golden/mcp/05.json");
    assert_snapshot(
        &golden,
        &json!({"result": {"instructions": result["instructions"]}}),
    );
}

#[tokio::test]
async fn the_mcp_tools_list_matches_its_snapshot() {
    let result = mcp_result("tools/list", json!({})).await;
    assert_snapshot(&crate_path("tests/fixtures/mcp-tools-list.json"), &result);
}

/// Every published contract, replayed twice against one server and compared with
/// its own recorded document.
///
/// The two captures of a scenario must agree, so no ordering, id or timestamp that
/// changes between requests can leak into an answer a client is built against, and
/// each must be the recorded answer. Every scenario is checked before the test
/// fails, so the first difference does not hide the rest. A recorded document with
/// no scenario fails the test too: nothing published may escape the replay. There
/// is no allowance file to waive a difference, because these documents are this
/// checkout's own: `tests/parity/golden/mcp/05.json` is a narrow recording the same
/// record command rewrites, for `the_instructions_are_the_recorded_text`, so the
/// directory may exist, but a ledger of excused differences may not.
#[tokio::test]
async fn every_scenario_replays_identically() {
    let ledger = crate_path("../../tests/parity/allowed-differences.json");
    assert!(
        !ledger.exists(),
        "{} exists: the replay compares whole documents and admits no exceptions, so a \
         difference can never be excused",
        ledger.display()
    );

    let db = TestDb::new().await.expect("a test database is available");
    let (app, token) = signed_in(&db).await;

    let mut offenders = Vec::new();
    for scenario in Scenario::ALL {
        let first = scenario.capture(&app, &token).await;
        let second = scenario.capture(&app, &token).await;
        if first != second {
            offenders.push(format!(
                "{}: the server answered two identical requests differently",
                scenario.name()
            ));
            continue;
        }
        if let Some(differs) = replay_difference(&scenario.snapshot(), &first) {
            offenders.push(format!("{}: {differs}", scenario.name()));
        }
    }

    let recorded = recorded_documents();
    let replayed: BTreeSet<PathBuf> = Scenario::ALL
        .iter()
        .map(|scenario| scenario.snapshot())
        .collect();
    offenders.extend(
        recorded
            .iter()
            .filter(|path| !replayed.contains(*path))
            .map(|path| format!("{} is recorded but replays in no scenario", path.display())),
    );

    assert!(
        offenders.is_empty(),
        "the published contracts do not all replay identically:\n{}",
        offenders.join("\n")
    );
}

/// The directory the MCP answers are recorded in.
fn recorded_directory() -> PathBuf {
    crate_path("tests/fixtures")
}

/// Every file recorded under `tests/fixtures`, in sorted name order so a failure
/// text does not depend on the directory's order.
fn recorded_documents() -> Vec<PathBuf> {
    let directory = recorded_directory();
    let mut names: Vec<PathBuf> = std::fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("cannot list {}: {error}", directory.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|error| panic!("cannot list {}: {error}", directory.display()))
                .path()
        })
        .filter(|path| path.is_file())
        .collect();
    names.sort();
    names
}
