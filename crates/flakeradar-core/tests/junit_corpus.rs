//! The `JUnit` corpus: what the parser answers for each report under `fixtures/junit/`.
//!
//! Each `fixtures/junit/<name>.xml` has one expected file per `line_base` in
//! `fixtures/junit/expected/`. It holds every parsed field, the Test fingerprint
//! and the Failure category, or the refusal text, so a change to parsing,
//! identity or classification shows up as a diff of those files. Issue keys kept
//! outside `FlakeRadar` depend on the fingerprints.
//!
//! After an intended change, rewrite the expected files with
//! `FLAKERADAR_RECORD_SNAPSHOTS=1` and review the diff.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::panic,
    reason = "a test fails loudly when a fixture or the parser is wrong"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use flakeradar_core::{
    classify::classify_failure, model::ExecutionStatus, parsing::ParsedCase, parsing::fingerprint,
    parsing::parse_junit_xml,
};
use serde_json::{Value, json};

/// Set to exactly `1`, the test writes the expected files instead of reading them.
///
/// The same variable as `flakeradar_test_support::RECORD_VARIABLE`. This crate
/// does not depend on the test-support crate, which would build the whole server
/// for its tests, so it repeats the variable and the compare-or-record step.
const RECORD_VARIABLE: &str = "FLAKERADAR_RECORD_SNAPSHOTS";

/// Both values the upload's `line_base` takes, so a parser that ignored it fails.
const LINE_BASES: [i64; 2] = [0, 1];

/// The directory holding the corpus reports.
fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/junit")
}

/// The files directly under `dir` that carry `extension`, sorted by name.
fn files_with(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("cannot list {}: {error}", dir.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|error| panic!("cannot list {}: {error}", dir.display()))
                .path()
        })
        .filter(|path| path.extension().is_some_and(|found| found == extension))
        .collect();
    paths.sort();
    paths
}

/// The name of the expected file for one report at one `line_base`.
fn expected_name(report: &Path, line_base: i64) -> String {
    let stem = report
        .file_stem()
        .unwrap_or_else(|| panic!("{} has no name", report.display()))
        .to_string_lossy();
    format!("{stem}.line_base{line_base}.json")
}

/// One parsed case, with the fingerprint and category the server derives from it.
fn case_answer(case: &ParsedCase) -> Value {
    let category = matches!(
        case.status,
        ExecutionStatus::Failed | ExecutionStatus::Error
    )
    .then(|| classify_failure(&case.message, &case.details).as_str());
    json!({
        "suite": case.suite,
        "classname": case.classname,
        "name": case.name,
        "status": case.status.as_str(),
        "duration": case.duration,
        "message": case.message,
        "details": case.details,
        "file": case.file,
        "line": case.line,
        "fingerprint": fingerprint(&case.suite, &case.classname, &case.name).as_str(),
        "category": category,
    })
}

/// What the parser answers for one report: its cases, or why it refused it.
fn answer(report: &[u8], line_base: i64) -> Value {
    match parse_junit_xml(report, line_base) {
        Ok(cases) => json!({"cases": cases.iter().map(case_answer).collect::<Vec<_>>()}),
        Err(error) => json!({"error": error.to_string()}),
    }
}

#[test]
fn every_corpus_report_parses_to_its_expected_answer() {
    let record = std::env::var(RECORD_VARIABLE).is_ok_and(|value| value == "1");
    let corpus = corpus_dir();
    let reports = files_with(&corpus, "xml");
    assert!(!reports.is_empty(), "no reports under {}", corpus.display());
    for report in &reports {
        let bytes = fs::read(report)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", report.display()));
        for line_base in LINE_BASES {
            let path = corpus
                .join("expected")
                .join(expected_name(report, line_base));
            let actual = answer(&bytes, line_base);
            if record {
                fs::write(&path, format!("{actual:#}\n"))
                    .unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
                continue;
            }
            let text = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
            let expected: Value = serde_json::from_str(&text)
                .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
            assert_eq!(
                actual,
                expected,
                "{}: the parser's answer changed. Rewrite it with {RECORD_VARIABLE}=1 and \
                 review the diff.",
                path.display()
            );
        }
    }
}

#[test]
fn no_expected_file_is_left_without_its_report() {
    let corpus = corpus_dir();
    let wanted: BTreeSet<String> = files_with(&corpus, "xml")
        .iter()
        .flat_map(|report| LINE_BASES.map(|line_base| expected_name(report, line_base)))
        .collect();
    let found: BTreeSet<String> = files_with(&corpus.join("expected"), "json")
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(found, wanted);
}
