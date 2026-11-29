//! The placeholder numbering a built statement shares with the ones a caller spells.
//!
//! No database: a bind list, a `VALUES` row and a placeholder run are strings.

// Rust guideline compliant 2026-07-21

#![expect(clippy::expect_used, reason = "a test fails loudly on a bad fixture")]

use std::panic;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use chrono::NaiveDate;
use sea_orm::Value;

use flakeradar_core::model::EntityKind;
use flakeradar_db::score_history;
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
    assert_eq!(
        renumber("$0000000000000000000000000000000000001", 4),
        "$5",
        "the parse limit is the value a run spells, not how many digits pad it, so a padded \
         placeholder renumbers instead of saturating"
    );
    assert_eq!(
        renumber("SELECT $0000000000000000000000000000000000001, $2", 1),
        "SELECT $2, $3",
        "a padded run takes its own number plus the offset and the placeholder after it \
         still moves"
    );
    assert_eq!(
        renumber("$0000", 0),
        "$0",
        "a run of nothing but zeroes folds to zero, which is no placeholder's number, and \
         stays that instead of saturating"
    );
    assert_eq!(
        renumber(&format!("${}{}", "0".repeat(36), "9".repeat(20)), 0),
        format!("${}", usize::MAX),
        "padding in front of a value past `usize::MAX` still saturates: the value is what \
         has to fit"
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
fn the_newest_history_lateral_binds_its_cut_off_day() {
    let history = score_history::newest_history_before(EntityKind::Test, "t", day());
    assert!(
        history.sql().contains("h.day <= $1::DATE"),
        "{}",
        history.sql()
    );
    assert_eq!(
        history.values(),
        [Value::from(day())].as_slice(),
        "the cut-off day is the lateral's one bind"
    );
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

    let mut reserved = Binds::after(5);
    reserved.eq("r.name", Value::from("acme/app"));
    let expected = reserved.suffix();
    let mut reserved = reserved.into_fragment();
    assert_eq!(
        reserved.sql(),
        " WHERE r.name = $5",
        "the text keeps the number the statement reserved: {expected}"
    );
    assert_eq!(reserved.values().len(), 1, "only the bound value travels");
    let mut inner = Fragment::new("y = $1");
    inner.bind(Value::from(7_i64));
    assert_eq!(
        reserved.embed(inner),
        "y = $6",
        "an embed continues after the number the fragment spent, not after its one value"
    );
    assert_eq!(
        reserved.values().len(),
        2,
        "both values travel, in the order their placeholders name"
    );
}

#[test]
fn a_reserved_fragment_numbers_an_embed_past_its_own_value() {
    let mut binds = Binds::after(3);
    binds.eq("x", Value::from(1_i64));
    let mut fragment = binds.into_fragment();
    assert_eq!(fragment.sql(), " WHERE x = $3");
    assert_eq!(fragment.values().len(), 1);

    let mut inner = Fragment::new("y = $1");
    inner.bind(Value::from(2_i64));
    assert_eq!(
        fragment.embed(inner),
        "y = $4",
        "the embed counts the placeholder the fragment spent, so it answers the number after $3 \
         rather than the $2 a count of values would give"
    );
    assert_eq!(
        fragment.values(),
        [Value::from(1_i64), Value::from(2_i64)].as_slice(),
        "the statement that takes the fragment binds the two in this order"
    );
    assert_eq!(
        fragment.bind(Value::from(3_i64)),
        "$5",
        "a bind of the fragment continues after what its text has spent, so it does not name a \
         number the embedded piece already took"
    );
    assert_eq!(
        fragment.values(),
        [Value::from(1_i64), Value::from(2_i64), Value::from(3_i64)].as_slice(),
        "and the value lands last, where $5 points"
    );
}

#[test]
fn an_empty_reservation_still_moves_an_embedded_fragment() {
    let mut builder = Binds::after(5);
    let mut history = Fragment::new("h.day <= $1::DATE");
    history.bind(Value::from(day()));
    let from_builder = builder.embed(history);

    let mut fragment = Binds::after(5).into_fragment();
    let mut history = Fragment::new("h.day <= $1::DATE");
    history.bind(Value::from(day()));
    assert_eq!(
        fragment.embed(history),
        "h.day <= $5::DATE",
        "an embed into the fragment answers what an embed into the builder answers: {from_builder}"
    );
    assert_eq!(
        fragment.values().len(),
        1,
        "nothing was bound before, but the reservation of $1..$4 is still spent"
    );
}

#[test]
fn successive_embeds_into_a_reserved_fragment_take_successive_numbers() {
    let mut binds = Binds::after(3);
    binds.eq("x", Value::from(1_i64));
    let mut fragment = binds.into_fragment();
    let mut first = Fragment::new("y = $1");
    first.bind(Value::from(2_i64));
    let mut second = Fragment::new("z = $1");
    second.bind(Value::from(3_i64));
    assert_eq!(
        fragment.embed(first),
        "y = $4",
        "the first embed continues after the spent $3"
    );
    assert_eq!(
        fragment.embed(second),
        "z = $5",
        "the second continues after what the first spent, so no number is named twice"
    );
    assert_eq!(fragment.values().len(), 3);
}

#[test]
#[should_panic(expected = "3 spent, 1 held")]
fn a_builder_refuses_a_fragment_that_belongs_to_another_statement() {
    let mut binds = Binds::after(3);
    binds.eq("x", Value::from(1_i64));
    let reserved = binds.into_fragment();
    let mut fresh = Binds::new();
    let answer = fresh.embed(reserved);
    assert!(
        answer.is_empty(),
        "the embed of a reserved fragment answered {answer} instead of refusing it"
    );
}

#[test]
#[should_panic(expected = "3 spent, 1 held")]
fn a_fragment_refuses_a_fragment_that_belongs_to_another_statement() {
    let mut binds = Binds::after(3);
    binds.eq("x", Value::from(1_i64));
    let reserved = binds.into_fragment();
    let mut outer = Fragment::new("a = $1");
    outer.bind(Value::from(9_i64));
    let answer = outer.embed(reserved);
    assert!(
        answer.is_empty(),
        "the embed of a reserved fragment answered {answer} instead of refusing it"
    );
}

#[test]
#[should_panic(expected = "0 spent, 1 held")]
fn a_builder_refuses_a_fragment_holding_more_values_than_it_spent() {
    let mut binds = Binds::after(0);
    binds.eq("x", Value::from(1_i64));
    let skewed = binds.into_fragment();
    let mut fresh = Binds::new();
    let answer = fresh.embed(skewed);
    assert!(
        answer.is_empty(),
        "the guard compares the two counts, so a fragment short the other way is refused too: \
         {answer}"
    );
}

/// The file and line a panic inside `panics` was reported at, or nothing when it did
/// not panic. The default hook is restored before this answers.
fn panic_site(panics: impl FnOnce() + panic::UnwindSafe) -> Option<(String, u32)> {
    let site = Arc::new(OnceLock::new());
    let recorded = Arc::clone(&site);
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if let Some(location) = info.location() {
            let _ = recorded.set((location.file().to_owned(), location.line()));
        }
    }));
    let _ = panic::catch_unwind(panics);
    panic::set_hook(previous);
    site.get().cloned()
}

#[test]
fn a_refused_condition_is_reported_at_the_call_that_asked_for_it() {
    let call = line!();
    // Everything the refusal needs is built inside the closure, so the closure holds
    // nothing a panic could leave half-changed.
    let site = panic_site(|| {
        let mut binds = Binds::after(3);
        binds.eq("x", Value::from(1_i64));
        let reserved = binds.into_fragment();
        let mut fresh = Binds::new();
        fresh.condition(reserved);
    });
    let reported = site.expect("the condition was refused, so the hook recorded a site");
    assert_eq!(
        reported.0,
        file!(),
        "a refusal that named another file came from inside the guard, not from the embed"
    );
    assert!(
        (call..line!()).contains(&reported.1),
        "the refusal named line {}, which is not the `condition` call of this test",
        reported.1
    );
}

#[test]
fn the_fragment_guard_survives_a_build_without_debug_assertions() {
    let path = crate_root().join(DB_SOURCE_DIR).join("sql.rs");
    let text = std::fs::read_to_string(&path).expect("this crate builds from its own sql.rs");
    assert!(
        text.contains("assert_renumerable"),
        "the embeds lost the guard that refuses a fragment of another statement"
    );
    let debug_only: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("debug_assert!"))
        .collect();
    assert!(
        debug_only.is_empty(),
        "a refusal written as a debug assertion is compiled out of a release build, which is \
         where text naming more placeholders than the values sent to PostgreSQL does the damage: \
         {debug_only:?}"
    );
}

/// The directory the renumbering rule is checked over, relative to this crate's root.
const DB_SOURCE_DIR: &str = "src";

/// The report entry for a line that doubles the dollar sign or opens a quoted body.
const KIND_DOLLAR_QUOTE: &str = "a dollar-quoted body";

/// The report entry for a line whose quoted span holds a placeholder number.
const KIND_QUOTED_PLACEHOLDER: &str = "a placeholder inside a single-quoted string";

/// This crate's root, from its manifest so the walk ignores the test process's directory.
fn crate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// Every `.rs` file under `crates/flakeradar-db/src/`, subdirectories included, each with
/// its text and its name relative to this crate's root (`src/sql.rs`).
fn db_sources() -> Vec<(String, String)> {
    let root = crate_root();
    let mut found = Vec::new();
    let mut pending = vec![root.join(DB_SOURCE_DIR)];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("the source tree is readable") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|kind| kind == "rs") {
                let text = std::fs::read_to_string(&path).expect("a source file is readable");
                let name = path
                    .strip_prefix(&root)
                    .expect("the file sits under this crate's root")
                    .to_string_lossy()
                    .into_owned();
                found.push((name, text));
            }
        }
    }
    found.sort();
    found
}

/// Whether the characters at `chars[start..]` open a quoted body: a non-empty run of ASCII
/// letters, digits and underscores whose first character is not a digit, then a dollar sign.
fn opens_a_quoted_body(chars: &[char], start: usize) -> bool {
    let first = chars.get(start).copied();
    if !first.is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_') {
        return false;
    }
    let mut end = start;
    while chars
        .get(end)
        .is_some_and(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
    {
        end += 1;
    }
    chars.get(end).copied() == Some('$')
}

/// Why a line cannot be renumbered, if it cannot: either it opens or contains a quoted
/// body, or a single-quoted span of it holds a placeholder number.
///
/// A quoted body is a doubled dollar sign, or a dollar sign, a tag of ASCII letters,
/// digits and underscores that starts on a letter or an underscore, and another dollar
/// sign. A single-quoted span is the text strictly between a pair of apostrophes, the
/// first with the second and the third with the fourth; an unpaired apostrophe opens no
/// span, so a prose possessive does not report. Inside either shape a dollar sign is
/// literal text, so moving the digits that follow one would change what the statement says.
fn quote_offence_kind(line: &str) -> Option<&'static str> {
    let chars: Vec<char> = line.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if *ch != '$' {
            continue;
        }
        if chars.get(index + 1).copied() == Some('$') || opens_a_quoted_body(&chars, index + 1) {
            return Some(KIND_DOLLAR_QUOTE);
        }
    }
    let mut open: Option<usize> = None;
    let mut spans = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        if *ch != '\'' {
            continue;
        }
        match open.take() {
            Some(start) => spans.push((start, index)),
            None => open = Some(index),
        }
    }
    let spells_a_placeholder = spans.iter().any(|(start, end)| {
        (start + 1..*end).any(|inner| {
            chars.get(inner).copied() == Some('$')
                && chars.get(inner + 1).is_some_and(char::is_ascii_digit)
        })
    });
    spells_a_placeholder.then_some(KIND_QUOTED_PLACEHOLDER)
}

/// Every line of `text` that a placeholder renumbering must not touch, each naming the
/// file, the line number and the line.
///
/// [`quote_offence_kind`] says which two shapes are reported; a line is reported once,
/// whichever of them it spells first.
fn dollar_quote_offences(name: &str, text: &str) -> Vec<String> {
    text.lines()
        .enumerate()
        .filter_map(|(number, line)| {
            quote_offence_kind(line)
                .map(|kind| format!("{name}:{}: {kind}: {}", number + 1, line.trim()))
        })
        .collect()
}

#[test]
fn no_statement_dollar_quotes_or_spells_a_placeholder_in_a_string() {
    let sources = db_sources();
    let deep = sources
        .iter()
        .filter(|(name, _)| name.matches('/').count() >= 2)
        .count();
    assert!(
        !sources.is_empty() && deep > 0,
        "the walk should read {DB_SOURCE_DIR}/ and its subdirectories, and found {deep} \
         nested files in {} top-level ones",
        sources.len()
    );
    let offences: Vec<String> = sources
        .iter()
        .flat_map(|(name, text)| dollar_quote_offences(name, text))
        .collect();
    assert!(
        offences.is_empty(),
        "these lines dollar-quote a body or spell a placeholder inside a single-quoted \
         string, which `renumber` cannot see:\n{}",
        offences.join("\n")
    );
}

#[test]
fn a_dollar_quoted_body_or_a_quoted_placeholder_is_flagged() {
    let body = dollar_quote_offences("src/reads.rs", "WHERE body = $$kept $1$$");
    assert_eq!(
        body,
        vec!["src/reads.rs:1: a dollar-quoted body: WHERE body = $$kept $1$$"],
        "a dollar-quoted body is reported once, with its file and line"
    );
    let text = dollar_quote_offences("src/reads.rs", "WHERE name = 'cost $1 each'");
    assert_eq!(
        text,
        vec![
            "src/reads.rs:1: a placeholder inside a single-quoted string: \
             WHERE name = 'cost $1 each'"
        ],
        "a placeholder spelled inside a quoted string is reported with its file and line"
    );
    // A line that spells neither is not reported, so the rule is not a blanket refusal
    // of dollar signs or of quoted text.
    for line in [
        "WHERE t.flaky_since IS NULL AND t.id = $1",
        "x = $1$",
        "WHERE note = '$not $x'",
        "/// the caller's body holds $1 for now",
    ] {
        let quiet = dollar_quote_offences("src/reads.rs", line);
        assert!(quiet.is_empty(), "{line} is reported: {quiet:?}");
    }
    // Two prose apostrophes on one line do pair, so a placeholder between them is a
    // quoted one: the rule reads the text between pairs, and never guesses at SQL.
    let prose = dollar_quote_offences(
        "src/sql.rs",
        "/// the caller's body holds $1 today's number",
    );
    assert_eq!(
        prose.len(),
        1,
        "a span between two prose apostrophes counts as quoted text: {prose:?}"
    );
    // A non-ASCII character on the line does not throw off the span, whose bounds are
    // counted in characters rather than bytes.
    let em_dash = dollar_quote_offences("src/reads.rs", "score — 'now $1 each' — day");
    assert_eq!(
        em_dash.len(),
        1,
        "a quoted span survives a non-ASCII character: {em_dash:?}"
    );
    // A line that spells both shapes is reported once, and its number counts from one.
    let both = dollar_quote_offences(
        "src/entity.rs",
        "SELECT 1;\nWHERE body = $$kept 'cost $1 each'$$\n",
    );
    assert_eq!(
        both,
        vec!["src/entity.rs:2: a dollar-quoted body: WHERE body = $$kept 'cost $1 each'$$"],
        "the two shapes make one offence for one line"
    );
}
