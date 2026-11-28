//! The placeholder numbering a built statement shares with the ones a caller spells.
//!
//! No database: a bind list, a `VALUES` row and a placeholder run are strings.

// Rust guideline compliant 2026-07-21

#![expect(clippy::expect_used, reason = "a test fails loudly on a bad fixture")]

use chrono::NaiveDate;
use sea_orm::Value;

use flakeradar_db::sql::{Binds, Fragment, placeholder_list, renumber, value_row};

/// The fixed day a fragment case binds, so the value comparison is exact.
fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 1).expect("a fixed day")
}

#[test]
fn a_condition_suffix_is_empty_without_conditions() {
    assert_eq!(Binds::new().suffix(), "");
}

#[test]
fn every_bound_value_comes_with_its_own_placeholder() {
    let mut binds = Binds::new();
    binds.eq("r.name", Value::from("acme/app"));
    binds.raw("t.flakiness_score > 0");
    let placeholder = binds.bind(Value::from(0.3));
    binds.raw(format!("t.flakiness_score >= {placeholder}"));
    assert_eq!(
        binds.suffix(),
        " WHERE r.name = $1 AND t.flakiness_score > 0 AND t.flakiness_score >= $2"
    );
    assert_eq!(binds.values().len(), 2);
}

#[test]
fn a_builder_that_starts_later_keeps_the_numbers_a_statement_reserved() {
    let mut binds = Binds::after(3);
    assert_eq!(binds.next(), "$3");
    binds.eq("p.name", Value::from("backend"));
    assert_eq!(binds.suffix(), " WHERE p.name = $3");
    assert_eq!(binds.into_values().len(), 1);
}

#[test]
fn a_value_row_numbers_every_column_from_its_start() {
    assert_eq!(value_row(1, 3), "($1, $2, $3)");
    assert_eq!(value_row(7, 2), "($7, $8)");
    assert_eq!(placeholder_list(4, 2), "$4, $5");
    assert_eq!(placeholder_list(3, 0), "");
}

#[test]
fn renumber_moves_every_placeholder_including_a_repeated_one() {
    assert_eq!(
        renumber("id = ANY($1::INTEGER[]) AND score >= $2 OR id = $1", 4),
        "id = ANY($5::INTEGER[]) AND score >= $6 OR id = $5",
        "every placeholder moves up by the offset, the second `$1` with the first"
    );
}

#[test]
fn renumber_with_no_offset_answers_its_input() {
    let text = "h.day <= $1::DATE AND s.score >= $2";
    assert_eq!(
        renumber(text, 0),
        text,
        "an offset of 0 leaves a statement as it stands"
    );
}

#[test]
fn renumber_leaves_a_dollar_that_is_not_a_placeholder_alone() {
    assert_eq!(
        renumber("$$ kept $$", 4),
        "$$ kept $$",
        "a doubled dollar sign quotes nothing and never moves"
    );
    assert_eq!(
        renumber("$tag$", 2),
        "$tag$",
        "a dollar sign that opens a quoted body is not a placeholder"
    );
}

#[test]
fn renumber_saturates_a_placeholder_too_large_for_usize() {
    let moved = renumber(&format!("x = ${}", "9".repeat(40)), 3);
    assert_eq!(
        moved,
        format!("x = ${}", usize::MAX),
        "a digit run that cannot fit saturates instead of overflowing"
    );
}

#[test]
fn a_fragment_numbers_its_own_binds_from_one() {
    let mut fragment = Fragment::new("h.day <= $1::DATE AND s.score >= $2");
    assert_eq!(fragment.bind(Value::from(day())), "$1");
    assert_eq!(fragment.bind(Value::from(0.3)), "$2");
    assert_eq!(fragment.sql(), "h.day <= $1::DATE AND s.score >= $2");
}

#[test]
fn embedding_a_fragment_moves_it_past_the_values_the_outer_holds() {
    let mut outer = Fragment::new("a = $1 AND b = $2");
    outer.bind(Value::from(1_i64));
    outer.bind(Value::from(2_i64));
    let mut inner = Fragment::new("c = $1 AND d = $2");
    inner.bind(Value::from(3_i64));
    inner.bind(Value::from(4_i64));
    assert_eq!(
        outer.embed(inner),
        "c = $3 AND d = $4",
        "the inner numbering continues after the two placeholders the outer holds"
    );
    assert_eq!(
        outer.values(),
        [
            Value::from(1_i64),
            Value::from(2_i64),
            Value::from(3_i64),
            Value::from(4_i64)
        ]
        .as_slice(),
        "the inner values append in bind order"
    );
}

#[test]
fn embedding_into_an_empty_fragment_answers_the_inner_text() {
    let mut outer = Fragment::new("x = 1");
    let mut inner = Fragment::new("y = $1");
    inner.bind(Value::from(7_i64));
    assert_eq!(
        outer.embed(inner),
        "y = $1",
        "nothing is held yet, so nothing moves"
    );
    assert_eq!(outer.values().len(), 1);
}

#[test]
fn a_fragments_parts_are_its_text_and_its_values() {
    let mut fragment = Fragment::new("h.day <= $1::DATE");
    fragment.bind(Value::from(day()));
    let (sql, values) = fragment.into_parts();
    assert_eq!(sql, "h.day <= $1::DATE");
    assert_eq!(values, vec![Value::from(day())]);
}

#[test]
fn a_condition_from_a_fragment_takes_the_next_numbers_of_the_builder() {
    let mut binds = Binds::new();
    binds.bind(Value::from(0.3));
    let mut history = Fragment::new("h.day <= $1::DATE");
    assert_eq!(
        history.bind(Value::from(day())),
        "$1",
        "a fragment numbers its own bind from one"
    );
    binds.condition(history);
    assert_eq!(
        binds.suffix(),
        " WHERE h.day <= $2::DATE",
        "the embedded condition takes the number after the builder's own bind"
    );
    assert_eq!(binds.values().len(), 2);
    assert_eq!(
        binds.values()[1],
        Value::from(day()),
        "the fragment's date binds after the builder's own"
    );
    assert_eq!(
        binds.bind(Value::from(0.9)),
        "$3",
        "the next bind continues after the fragment's values"
    );
}

#[test]
fn a_builder_embeds_a_fragment_without_adding_a_condition() {
    let mut binds = Binds::new();
    binds.bind(Value::from(0.3));
    let mut history = Fragment::new("h.day <= $1::DATE");
    history.bind(Value::from(day()));
    assert_eq!(
        binds.embed(history),
        "h.day <= $2::DATE",
        "embedding answers the same text the condition case gets"
    );
    assert_eq!(binds.suffix(), "", "embedding alone adds no condition");
    assert_eq!(binds.values().len(), 2);
    assert_eq!(binds.next(), "$3");
}

#[test]
fn an_embedded_fragment_skips_the_numbers_a_statement_reserved() {
    let mut binds = Binds::after(5);
    let mut history = Fragment::new("h.day <= $1::DATE");
    history.bind(Value::from(day()));
    assert_eq!(
        binds.embed(history),
        "h.day <= $5::DATE",
        "the offset counts the reserved placeholders, not the values held"
    );
    assert_eq!(binds.values().len(), 1);
    assert_eq!(binds.next(), "$6");
}

#[test]
fn a_fragment_with_no_binds_is_embedded_as_it_stands() {
    let mut binds = Binds::new();
    assert_eq!(
        binds.embed(Fragment::new("t.deleted_at IS NULL")),
        "t.deleted_at IS NULL",
        "a fragment with nothing to bind needs no number"
    );
    assert!(
        binds.values().is_empty(),
        "the builder still holds no values: {:?}",
        binds.values()
    );
    assert_eq!(binds.next(), "$1", "nothing was spent");
    binds.condition(Fragment::new("t.deleted_at IS NULL"));
    assert_eq!(binds.suffix(), " WHERE t.deleted_at IS NULL");
    assert!(
        binds.values().is_empty(),
        "a condition with no bind adds no value: {:?}",
        binds.values()
    );
}

#[test]
fn a_builder_becomes_a_fragment_of_its_own_suffix() {
    let empty = Binds::new().into_fragment();
    assert_eq!(empty.sql(), "", "a bare builder has no WHERE clause");
    assert!(
        empty.values().is_empty(),
        "a bare builder binds nothing: {:?}",
        empty.values()
    );

    let mut binds = Binds::new();
    binds.eq("r.name", Value::from("acme/app"));
    binds.bind(Value::from(0.3));
    let expected = binds.suffix();
    let fragment = binds.into_fragment();
    assert_eq!(fragment.sql(), expected, "the text is the builder's suffix");
    assert_eq!(fragment.values().len(), 2);
}
