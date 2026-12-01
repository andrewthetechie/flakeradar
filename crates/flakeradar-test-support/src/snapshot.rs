//! Committed snapshot files, compared whole with what a test produces.
//!
//! A snapshot test compares a JSON value with a file under version control, so
//! a change to a published contract shows up in review as a diff of that file.
//! With [`RECORD_VARIABLE`] set to `1` the test writes the file instead.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::panic,
    reason = "a snapshot that differs fails the test calling it"
)]

use std::path::Path;

use serde_json::Value;

/// Set to exactly `1`, a snapshot test writes its file instead of reading it.
///
/// `CONTRIBUTING.md` (*Snapshots*) documents the command that sets it. The
/// `flakeradar-core` corpus test reads the same variable.
pub const RECORD_VARIABLE: &str = "FLAKERADAR_RECORD_SNAPSHOTS";

/// Whether this run writes snapshots rather than comparing them.
fn recording() -> bool {
    std::env::var(RECORD_VARIABLE).as_deref() == Ok("1")
}

/// Compares `actual` with the snapshot at `path`, or writes it when recording.
///
/// The file holds `actual` pretty-printed with sorted keys and a final newline.
/// The comparison is of JSON values, so whitespace in the file does not matter.
///
/// # Panics
///
/// Panics when the file differs from `actual`, naming the command that
/// rewrites it, and when the file cannot be read, parsed or written.
pub fn assert_snapshot(path: &Path, actual: &Value) {
    check(path, actual, recording());
}

/// Writes `actual` to `path` when `record` is set, and compares the two otherwise.
fn check(path: &Path, actual: &Value, record: bool) {
    if record {
        std::fs::write(path, format!("{actual:#}\n"))
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
        return;
    }
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let expected: Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
    assert!(
        *actual == expected,
        "{} no longer matches. Rewrite it with {RECORD_VARIABLE}=1 and review the diff. \
         The answer is:\n{actual:#}",
        path.display()
    );
}

#[cfg(test)]
mod tests {
    //! Recording and comparing go through the private `check`, so neither test
    //! has to set the process environment.

    use std::path::PathBuf;

    use serde_json::json;

    use super::check;

    /// A file path no other test in this process uses.
    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "flakeradar-snapshot-{}-{name}.json",
            std::process::id()
        ))
    }

    #[test]
    fn a_recorded_snapshot_is_pretty_json_that_then_compares_equal() {
        let path = scratch("recorded");
        let value = json!({"b": [1, 2], "a": "text"});
        check(&path, &value, true);
        let text = std::fs::read_to_string(&path).expect("the snapshot was written");
        assert_eq!(
            text,
            "{\n  \"a\": \"text\",\n  \"b\": [\n    1,\n    2\n  ]\n}\n"
        );
        check(&path, &value, false);
        std::fs::remove_file(&path).expect("the snapshot is removed");
    }

    /// Runs a failing `check` against a file holding `text`, removes the file,
    /// then re-raises the panic.
    fn check_against(name: &str, text: &str, actual: &serde_json::Value) {
        let path = scratch(name);
        std::fs::write(&path, text).expect("the scratch file is written");
        let outcome = std::panic::catch_unwind(|| check(&path, actual, false));
        std::fs::remove_file(&path).expect("the scratch file is removed");
        std::panic::resume_unwind(outcome.expect_err("every caller expects a failure"));
    }

    #[test]
    #[should_panic(expected = "no longer matches. Rewrite it with FLAKERADAR_RECORD_SNAPSHOTS=1")]
    fn a_changed_answer_fails_and_names_the_record_command() {
        check_against("changed", "{\"answer\": 1}", &json!({"answer": 2}));
    }

    #[test]
    #[should_panic(expected = "is not JSON")]
    fn a_snapshot_that_is_not_json_fails() {
        check_against("not-json", "answer: 1", &json!({"answer": 1}));
    }

    #[test]
    #[should_panic(expected = "cannot read")]
    fn a_missing_snapshot_fails() {
        check(&scratch("missing"), &json!({}), false);
    }

    #[test]
    #[should_panic(expected = "cannot write")]
    fn a_snapshot_that_cannot_be_written_fails() {
        check(&std::env::temp_dir(), &json!({}), true);
    }
}
