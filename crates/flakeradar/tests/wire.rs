//! The OpenAPI document this build serves, recorded as the frontend's contract.
//!
//! The dashboard's TypeScript shapes are compared against the snapshot this test
//! writes, so a Rust answer that changes shape fails here before the two sides of
//! the wire drift apart. Recording is opt-in through an environment variable, so
//! the file cannot silently change: a differing document fails the comparison and
//! reports both texts.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test that cannot read the document or its recording has failed"
)]

/// The document this build serves, compared byte for byte with the recording.
///
/// With `FLAKERADAR_RECORD_OPENAPI` set to exactly `1` the test writes the file
/// instead and asserts nothing else, which is how a deliberate change to the
/// document is recorded.
#[test]
fn the_openapi_snapshot_is_the_document() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../frontend/openapi.json");
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(
            &serde_json::to_value(flakeradar::docs::document())
                .expect("the document is serialisable")
        )
        .expect("the document is serialisable")
    );
    if std::env::var("FLAKERADAR_RECORD_OPENAPI").is_ok_and(|value| value == "1") {
        std::fs::write(&path, &text).expect("the recording path is writable");
        return;
    }
    let recorded = std::fs::read_to_string(&path).expect("frontend/openapi.json is readable");
    assert_eq!(
        recorded, text,
        "recorded document:\n{recorded}\ndocument this build serves:\n{text}"
    );
}
