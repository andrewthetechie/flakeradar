//! What this module promises, asserted from outside it.

// Rust guideline compliant 2026-07-21

use flakeradar_core::{text::cap, text::split_wire_lines, text::strip_wire_whitespace};

#[test]
fn strip_wire_whitespace_removes_the_whole_whitespace_set() {
    assert_eq!(
        strip_wire_whitespace("\x1c\x1d\x1e\x1f\n\t a b \u{85}\u{a0}"),
        "a b"
    );
    assert_eq!(strip_wire_whitespace(""), "");
}

#[test]
fn split_wire_lines_splits_on_every_wire_break() {
    assert_eq!(
        split_wire_lines("a\nb\rc\r\nd\u{0b}e\u{0c}f\u{1c}g"),
        ["a", "b", "c", "d", "e", "f", "g"]
    );
    assert_eq!(
        split_wire_lines("a\u{85}b\u{2028}c\u{2029}"),
        ["a", "b", "c"]
    );
}

#[test]
fn split_wire_lines_drops_the_trailing_break_only() {
    assert_eq!(split_wire_lines("a\n"), ["a"]);
    assert_eq!(split_wire_lines("a\n\n"), ["a", ""]);
    assert!(split_wire_lines("").is_empty(), "empty input has no lines");
    assert_eq!(split_wire_lines("\n"), [""]);
}

#[test]
fn cap_counts_code_points_and_keeps_the_marker_inside_the_limit() {
    let text = "é".repeat(30);
    let capped = cap(&text, 20);
    assert_eq!(capped.chars().count(), 20);
    assert!(capped.ends_with(flakeradar_core::text::TRUNCATION_MARKER));
    assert_eq!(cap("short", 20), "short");
}
