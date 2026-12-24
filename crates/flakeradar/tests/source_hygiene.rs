//! Six properties of this workspace's own source, checked from outside it.
//!
//! All are rules a compiler cannot see: that every log event carries a name and a
//! static message, that every hand-written file carries the compliance marker, that
//! the Report route module owns no database write, that the SQL literals of the
//! tier rule live only in the module that owns them, that the GitHub modules
//! name their settings only through the projection, and that every consumer of the
//! supported PostgreSQL major states the version `.github/postgres-version` holds.
//! Each rule is a function over the text of one file, so a test can feed it a
//! violation as well as the tree, and every violation shape this file is named for
//! has a case that runs through it.
//!
//! This file is the one the logging check skips: it spells the macros it looks
//! for.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when the tree, or a line of its own fixture text, \
              is not what it expects"
)]

use std::path::{Path, PathBuf};

/// The workspace root, two directories above this crate's manifest.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            directory.join("Cargo.toml").is_file() && directory.join("crates").is_dir()
        })
        .expect("the workspace root holds Cargo.toml and crates/")
        .to_path_buf()
}

/// Every `.rs` file under `crates/`, with its text and its path from the root.
fn sources() -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut pending = vec![workspace_root().join("crates")];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("the source tree is readable") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|kind| kind == "rs") {
                let text = std::fs::read_to_string(&path).expect("a source file is readable");
                let name = path
                    .strip_prefix(workspace_root())
                    .expect("the file sits under the workspace root")
                    .to_string_lossy()
                    .into_owned();
                found.push((name, text));
            }
        }
    }
    found
}

/// The marker `docs/agents/code-standards-rust.md` asks a compliant file to carry.
const COMPLIANCE_MARKER: &str = "// Rust guideline compliant 2026-07-21";

/// Whether `name` is a file that must carry the compliance marker but does not.
///
/// The SeaORM entities are generated, so there is no hand-written file to check.
fn lacks_the_marker(name: &str, text: &str) -> bool {
    !name.contains("/entities/") && !text.lines().any(|line| line == COMPLIANCE_MARKER)
}

/// Every hand-written source file carries the compliance marker.
#[test]
fn every_source_file_carries_the_compliance_marker() {
    let missing: Vec<String> = sources()
        .into_iter()
        .filter(|(name, text)| lacks_the_marker(name, text))
        .map(|(name, _)| name)
        .collect();
    assert!(
        missing.is_empty(),
        "these files lack `{COMPLIANCE_MARKER}`:\n{}",
        missing.join("\n")
    );
}

/// The marker check flags a bare file and passes a marked or generated one.
#[test]
fn the_marker_check_flags_only_a_hand_written_file_without_it() {
    let marked = format!("//! Docs.\n\n{COMPLIANCE_MARKER}\n\nuse std::fmt;\n");
    assert!(lacks_the_marker("crates/a/src/b.rs", "use std::fmt;\n"));
    assert!(!lacks_the_marker("crates/a/src/b.rs", &marked));
    assert!(!lacks_the_marker(
        "crates/flakeradar-db/src/entities/jobs.rs",
        "use sea_orm::entity::prelude::*;\n"
    ));
}

/// The three SQL spellings of the tier rule, which `crates/flakeradar-db/src/tier.rs` owns.
const TIER_LITERALS: &[&str] = &[
    "flaky_since IS NOT NULL",
    "flaky_since IS NULL AND",
    "flakiness_score > 0",
];

/// The one file allowed to carry [`TIER_LITERALS`], because it is the single home of
/// the SQL shapes the filters, counts and gauges read.
const TIER_MODULE: &str = "crates/flakeradar-db/src/tier.rs";

/// The database module whose SQL those shapes must not be restated in.
const TIER_SCAN_DIR: &str = "crates/flakeradar-db/src/";

/// The second literal of the criterion: a tier `CASE` spelled without an alias, which
/// [`TIER_LITERALS`] does not cover because `tier_case` always names its alias between
/// `WHEN` and `flaky_since`.
const TIER_CASE_LITERAL: &str = "CASE WHEN flaky_since";

/// Every line of a non-tier file under `crates/flakeradar-db/src/` that spells part
/// of the classification, each naming the file, the line and the line itself.
///
/// The match is case-sensitive, like `rg`'s default, and files outside the scanned
/// directory answer nothing at all.
fn tier_literal_offences(name: &str, text: &str) -> Vec<String> {
    if !name.starts_with(TIER_SCAN_DIR) || name == TIER_MODULE {
        return Vec::new();
    }
    let mut offences = Vec::new();
    for (number, line) in text.lines().enumerate() {
        for literal in TIER_LITERALS.iter().copied() {
            if line.contains(literal) {
                offences.push(format!("{name}:{}: {literal}: {}", number + 1, line.trim()));
            }
        }
    }
    offences
}

/// The classification lives in `tier.rs` and nowhere else in the database crate: no
/// filter, count or gauge restates it, and no gauge spells its own `CASE`.
#[test]
fn classification_literals_live_only_in_tier() {
    let sources = sources();
    let offences: Vec<String> = sources
        .iter()
        .flat_map(|(name, text)| tier_literal_offences(name, text))
        .collect();
    assert!(
        offences.is_empty(),
        "these lines restate the classification outside `{TIER_MODULE}`:\n{}",
        offences.join("\n")
    );
    let metrics = sources
        .iter()
        .find(|(name, _)| name == "crates/flakeradar-db/src/metrics.rs")
        .expect("the metrics module is a source file");
    assert!(
        !metrics.1.contains(TIER_CASE_LITERAL),
        "{TIER_CASE_LITERAL} is spelled in {}, which must splice `tier::tier_case`",
        metrics.0
    );
}

/// A literal written back into a database module is flagged, and the same line in the
/// module that owns the classification is not.
#[test]
fn a_tier_literal_outside_the_tier_module_is_flagged() {
    let line = "    conditions.raw(\"t.flakiness_score > 0\");\n";
    let offences = tier_literal_offences("crates/flakeradar-db/src/reads.rs", line);
    assert_eq!(
        offences,
        vec![
            "crates/flakeradar-db/src/reads.rs:1: flakiness_score > 0: \
              conditions.raw(\"t.flakiness_score > 0\");"
        ],
        "the literal in a non-tier database file is reported with its file and line"
    );
    assert!(
        tier_literal_offences(TIER_MODULE, line).is_empty(),
        "the module that owns the shapes is exempt: {:?}",
        tier_literal_offences(TIER_MODULE, line)
    );
    // Every literal is caught, and a file outside the scanned directory answers
    // nothing even when it spells them — this file is such a file.
    for literal in TIER_LITERALS {
        let text = format!("filter.raw(\"{alias}.{literal}\");\n", alias = "t");
        assert!(
            !tier_literal_offences("crates/flakeradar-db/src/metrics.rs", &text).is_empty(),
            "{literal} is not caught: {text}"
        );
        assert!(
            tier_literal_offences("crates/flakeradar-db/src/tier.rs", &text).is_empty(),
            "{literal} is caught inside the tier module"
        );
    }
    // A line that spells none of them is not reported, so the rule is not a blanket
    // refusal of the database module.
    let quiet = tier_literal_offences(
        "crates/flakeradar-db/src/reads.rs",
        "binds.raw(\"t.flaky_since IS NULL\");\n",
    );
    assert!(quiet.is_empty(), "an unrelated line is reported: {quiet:?}");
}

/// The flat filing setting fields the projection exists to wrap.
const FLAT_FILING_FIELDS: [&str; 7] = [
    "settings.issue_min_score",
    "settings.issue_min_proven_flakes",
    "settings.issue_min_failures",
    "settings.sync_batch",
    "settings.fixed_streak",
    "settings.close_fixed",
    "settings.reopen_days",
];

/// The directory whose modules must read the `Settings::filing` projection instead
/// of the flat fields, and which this scan covers alongside the settings tool
/// `crates/flakeradar/src/mcp/tools/get_settings.rs`.
const GITHUB_SCAN_DIR: &str = "crates/flakeradar/src/trackers/";

/// The settings tool the scan covers as well as the directory: it answers the same
/// filing gates, so it reads the projection too.
const GITHUB_TOOL_FILE: &str = "crates/flakeradar/src/mcp/tools/get_settings.rs";

/// Every line of a file under `crates/flakeradar/src/trackers/`, or of the settings
/// tool `crates/flakeradar/src/mcp/tools/get_settings.rs`, that names a flat filing
/// setting field, each naming the file, the line and the line itself.
///
/// No scanned file is exempt: every Tracker module and the settings tool reads the
/// projection. The match is case-sensitive, like `rg`'s default, and files outside
/// the directory and the tool answer nothing at all.
fn github_flat_read_offences(name: &str, text: &str) -> Vec<String> {
    if !name.starts_with(GITHUB_SCAN_DIR) && name != GITHUB_TOOL_FILE {
        return Vec::new();
    }
    let mut offences = Vec::new();
    for (number, line) in text.lines().enumerate() {
        if FLAT_FILING_FIELDS.iter().any(|field| line.contains(field)) {
            offences.push(format!("{name}:{}: {}", number + 1, line.trim()));
        }
    }
    offences
}

/// The Tracker modules and the settings tool read their configuration through the
/// `filing()` projection: no source file under `crates/flakeradar/src/trackers/`, and
/// not `crates/flakeradar/src/mcp/tools/get_settings.rs`, names a flat filing field
/// of `Settings`.
#[test]
fn the_github_modules_and_the_settings_tool_read_the_projection_not_the_flat_fields() {
    let offences: Vec<String> = sources()
        .iter()
        .flat_map(|(name, text)| github_flat_read_offences(name, text))
        .collect();
    assert!(
        offences.is_empty(),
        "these lines read a flat filing setting field; `Settings::filing()` answers \
         the projection:\n{}",
        offences.join("\n")
    );
}

/// A flat read written back into a Tracker module is flagged, and neither the
/// projection call nor an unrelated line is.
#[test]
fn a_flat_github_read_inside_the_github_modules_is_flagged() {
    let offences = github_flat_read_offences(
        "crates/flakeradar/src/trackers/filing.rs",
        "    let score = settings.issue_min_score;\n",
    );
    assert_eq!(
        offences,
        vec![
            "crates/flakeradar/src/trackers/filing.rs:1: \
              let score = settings.issue_min_score;"
        ],
        "the flat read is reported with its file and line"
    );
    // The settings tool is covered by the same rule.
    assert_eq!(
        github_flat_read_offences(
            "crates/flakeradar/src/mcp/tools/get_settings.rs",
            "    let score = settings.sync_batch;\n",
        ),
        vec![
            "crates/flakeradar/src/mcp/tools/get_settings.rs:1: \
              let score = settings.sync_batch;"
        ],
        "the flat read is reported in the settings tool as well"
    );
    // The projection call spells no flat field, so it never reads as an offence,
    // and neither does a line that names no filing setting at all.
    for text in [
        "    let score = settings.filing().issue_min_score;\n",
        "    let url = &settings.public_url;\n",
    ] {
        let clean = github_flat_read_offences("crates/flakeradar/src/trackers/notes.rs", text);
        assert!(clean.is_empty(), "{text:?} is reported: {clean:?}");
    }
    // A file outside the scanned directory answers nothing even when it spells the
    // field — this file is such a file.
    assert!(
        github_flat_read_offences(
            "crates/flakeradar/tests/trackers/filing.rs",
            "    let score = settings.issue_min_score;\n",
        )
        .is_empty(),
        "a file outside the Tracker modules is scanned"
    );
}

/// How one logging call breaks the rule.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum LoggingOffence {
    /// The event carries no `name:`.
    Unnamed,
    /// The message formats a value into its text instead of naming it as a field.
    Interpolated,
}

/// The macros that write a log event, whatever path they are reached through.
const LOG_MACROS: &[&str] = &["info!", "warn!", "error!", "debug!", "trace!", "event!"];

/// Every log event in `text` that breaks the rule, by line number.
///
/// A call is recognized with or without a path, and even when the path sits on the
/// line above, because either spelling hides an event from a search for one literal.
fn logging_offences(text: &str) -> Vec<(usize, LoggingOffence)> {
    let mut offences = Vec::new();
    for name in LOG_MACROS {
        for at in macro_calls(text, name) {
            let Some(call) = call_body(text, at) else {
                continue;
            };
            let line = line_of(text, at);
            if !call.contains("name:") {
                offences.push((line, LoggingOffence::Unnamed));
            }
            if interpolated_message(call) {
                offences.push((line, LoggingOffence::Interpolated));
            }
        }
    }
    offences.sort();
    offences
}

/// Where each call of the macro `name` starts in `text`.
fn macro_calls(text: &str, name: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut from = 0;
    while let Some(offset) = text.get(from..).and_then(|rest| rest.find(name)) {
        let at = from + offset;
        let before = text.get(..at).unwrap_or_default();
        // Reached through any path, or written plain: either is an event. Only text
        // that merely ends in the macro's letters, such as `my_info!`, is not.
        let plain_or_path = before
            .chars()
            .next_back()
            .is_none_or(|last| !(last.is_ascii_alphanumeric() || last == '_' || last == ':'))
            || before.ends_with("::");
        if plain_or_path {
            starts.push(at);
        }
        from = at + name.len();
    }
    starts
}

/// The text of the call whose macro starts at `at`, through its matching `)`.
fn call_body(text: &str, at: usize) -> Option<&str> {
    let rest = text.get(at..)?;
    let open = rest.find('(')?;
    let mut depth = 0usize;
    let mut in_text = false;
    let mut escaped = false;
    for (offset, ch) in rest.char_indices().skip(open) {
        if in_text {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_text = false;
            }
            continue;
        }
        match ch {
            '"' => in_text = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return rest.get(..offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// The one-based line `at` sits on.
fn line_of(text: &str, at: usize) -> usize {
    text.get(..at).unwrap_or_default().lines().count()
}

/// Whether the call's message formats a value into its text.
///
/// Both shapes count: the interpolation written into the message, and the message
/// built by `format!` and passed in, which a search inside the call cannot see.
fn interpolated_message(call: &str) -> bool {
    let mut in_text = false;
    let mut escaped = false;
    let mut text = String::new();
    for ch in call.chars() {
        if in_text {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' => escaped = true,
                '"' => {
                    if text.contains('{') {
                        return true;
                    }
                    text.clear();
                    in_text = false;
                }
                _ => text.push(ch),
            }
        } else if ch == '"' {
            in_text = true;
        }
    }
    false
}

/// Every `tracing` event carries a `name:` and a message that formats nothing.
#[test]
fn every_log_event_is_named_and_unformatted() {
    let mut unnamed = Vec::new();
    let mut interpolated = Vec::new();
    for (name, text) in sources() {
        if name.ends_with("tests/source_hygiene.rs") {
            continue;
        }
        for (line, offence) in logging_offences(&text) {
            match offence {
                LoggingOffence::Unnamed => unnamed.push(format!("{name}:{line}")),
                LoggingOffence::Interpolated => interpolated.push(format!("{name}:{line}")),
            }
        }
    }
    assert!(
        unnamed.is_empty(),
        "these events carry no name:\n{}",
        unnamed.join("\n")
    );
    assert!(
        interpolated.is_empty(),
        "these events format a value into their message instead of naming it as a field; \
         M-LOG-STRUCTURED wants the values beside a static template:\n{}",
        interpolated.join("\n")
    );
}

/// The violation shapes the logging check is named for, each fed through it.
#[test]
fn each_logging_violation_is_caught() {
    let text = r#"
use tracing::info;
    let message = format!("value {x}");
    tracing::error!(name: "a.b.c", "{message}");
    info!("unnamed through an import {x}");
    warn!("unnamed through an import");
    tracing::event!(tracing::Level::INFO, "unnamed event macro");
    tracing::info!(name: "a.b.d", "inline format {x}");
    tracing::
        warn!("split across a line");
    tracing::info!(name: "a.b.e", count = 2, "sent a batch");
"#;
    let found = logging_offences(text);
    for needle in [
        "info!(\"unnamed through an import",
        "warn!(\"unnamed through an import\")",
        "tracing::event!(tracing::Level::INFO",
        "warn!(\"split across a line\")",
    ] {
        let line = line_holding(text, needle);
        assert!(
            found.contains(&(line, LoggingOffence::Unnamed)),
            "{needle} is not caught as an unnamed event: {found:?}"
        );
    }
    for needle in ["\"{message}\"", "inline format {x}"] {
        let line = line_holding(text, needle);
        assert!(
            found.contains(&(line, LoggingOffence::Interpolated)),
            "{needle} is not caught as a formatted message: {found:?}"
        );
    }
    // The named event with a static message is the control on the control.
    let quiet = line_holding(text, "count = 2");
    assert!(
        !found.iter().any(|(line, _)| *line == quiet),
        "a named event with a static message is reported: {found:?}"
    );
    // The pre-built message is reported on the event's own line, not the `format!`'s.
    assert_eq!(
        found
            .iter()
            .filter(|(_, offence)| matches!(offence, LoggingOffence::Interpolated))
            .count(),
        3,
        "the three events that format a value are reported once each: {found:?}"
    );
}

/// The one-based line of `needle` in `text`.
fn line_holding(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("the control holds {needle:?}"))
        + 1
}

/// The target every operation span of a database function carries.
const DB_OPERATION_TARGET: &str = "flakeradar_otel";

/// Every operation attribute in `text` that is not the exact safe shape.
///
/// An argument capture would put a Report's body, a credential or a query value
/// into a span, so every operation span names its operation and nothing else:
/// `target`, a literal `name`, `skip_all`, and only a matching
/// `fields(db.operation.name = "<the same literal>")`.
fn instrument_offences(text: &str) -> Vec<String> {
    let mut offences = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((index, line)) = lines.next() {
        let trimmed = line.trim_start();
        let body = trimmed
            .strip_prefix("#[tracing::instrument(")
            .or_else(|| trimmed.strip_prefix("#[instrument("))
            .or_else(|| trimmed.strip_prefix("#![tracing::instrument("))
            .or_else(|| trimmed.strip_prefix("#![instrument("));
        let Some(body) = body else {
            continue;
        };
        let number = index + 1;
        let mut attribute = body.to_owned();
        // An attribute may span several lines; follow it to its closing `)]`.
        while !attribute.contains(")]") {
            let Some((_, next)) = lines.next() else {
                break;
            };
            attribute.push('\n');
            attribute.push_str(next);
        }
        if !attribute.contains(DB_OPERATION_TARGET) {
            continue;
        }
        let normalized = attribute.split_whitespace().collect::<Vec<_>>().join(" ");
        let Some(rest) = normalized.strip_suffix(")]") else {
            offences.push(format!("{number}: incomplete attribute: {}", line.trim()));
            continue;
        };
        let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
        let name = parts
            .get(1)
            .and_then(|part| part.strip_prefix("name = \""))
            .and_then(|name| name.strip_suffix('"'));
        let field = parts
            .get(3)
            .and_then(|part| part.strip_prefix("fields(db.operation.name = \""))
            .and_then(|field| field.strip_suffix("\")"));
        let exact = parts.len() == 4
            && parts.first().copied() == Some(&format!("target = \"{DB_OPERATION_TARGET}\""))
            && parts.get(2).copied() == Some("skip_all")
            && name.is_some()
            && field.is_some()
            && name == field;
        if !exact {
            offences.push(format!(
                "{number}: not the exact skip_all operation shape: {}",
                line.trim()
            ));
        }
    }
    offences
}

/// Every database operation span skips its arguments and records no error or return.
#[test]
fn every_database_operation_span_skips_its_arguments() {
    let offenders: Vec<String> = sources()
        .iter()
        .filter(|(name, _)| !name.ends_with("tests/source_hygiene.rs"))
        .flat_map(|(name, text)| {
            instrument_offences(text)
                .into_iter()
                .map(move |offence| format!("{name}:{offence}"))
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "these operation attributes capture arguments or results:\n{}",
        offenders.join("\n")
    );
}

/// The attribute check flags every violation and passes only the exact shape.
#[test]
fn an_operation_attribute_that_does_not_skip_all_is_flagged() {
    let good = "    #[tracing::instrument(target = \"flakeradar_otel\", name = \"list tests\", \
                skip_all, fields(db.operation.name = \"list tests\"))]";
    assert!(instrument_offences(good).is_empty(), "{good}");
    let bare = "#[instrument(target = \"flakeradar_otel\", name = \"list tests\", \
                skip_all, fields(db.operation.name = \"list tests\"))]";
    assert!(instrument_offences(bare).is_empty(), "{bare}");
    for bad in [
        "#[tracing::instrument(target = \"flakeradar_otel\", \
         name = \"list tests\")]",
        "#[tracing::instrument(target = \"flakeradar_otel\", \
         name = \"list tests\", skip_all, err)]",
        "#[tracing::instrument(target = \"flakeradar_otel\", name = \"list tests\", \
         skip_all, fields(repo = repo))]",
        "#[instrument(target = \"flakeradar_otel\", name = \"list tests\", \
         skip_all, fields(db.operation.name = \"other\"))]",
        "#[tracing::instrument(target = \"flakeradar_otel\", name = \"list tests\", \
         skip_all, fields(db.operation.name = \"list tests\"), retval)]",
    ] {
        assert!(!instrument_offences(bad).is_empty(), "{bad}");
    }
    let other_target = "#[tracing::instrument(target = \"flakeradar\", name = \"x\")]";
    assert!(
        instrument_offences(other_target).is_empty(),
        "{other_target}"
    );
}

/// The shapes by which a route module would own a database write of its own.
///
/// The Report route used to hold all of them; the queue writes are
/// `flakeradar_db::report_intake`'s now, so one of these shapes in that module
/// means the split its own doc states has slipped.
const ROUTE_WRITE_SHAPES: &[&str] = &[
    "Entity::insert",
    "Entity::update",
    "Entity::delete",
    ".begin()",
    "TransactionTrait",
];

/// The Report route module: the one route whose queue writes now live in
/// `flakeradar-db`.
const REPORT_ROUTE: &str = "crates/flakeradar/src/routes/reports.rs";

/// Every line of `text` that owns a database write, one entry per shape it holds.
fn route_write_offences(text: &str) -> Vec<String> {
    let mut offences = Vec::new();
    for (number, line) in text.lines().enumerate() {
        for shape in ROUTE_WRITE_SHAPES.iter().copied() {
            if line.contains(shape) {
                offences.push(format!("{}: {shape}: {}", number + 1, line.trim()));
            }
        }
    }
    offences
}

/// The Report route module owns no entity write, no transaction open and no
/// `TransactionTrait`.
#[test]
fn the_report_route_owns_no_database_write() {
    let text = std::fs::read_to_string(workspace_root().join(REPORT_ROUTE))
        .expect("the Report route module is readable");
    let offences = route_write_offences(&text);
    assert!(
        offences.is_empty(),
        "{REPORT_ROUTE} owns a database write, which belongs in `flakeradar-db`:\n{}",
        offences.join("\n")
    );
}

/// Each write shape the route check is named for, each fed through it.
///
/// This file is the one the first two tree checks skip because it spells what it
/// looks for, so writing the shapes out here is not an offence against them.
#[test]
fn each_route_write_shape_is_reported() {
    let text = "reports::Entity::insert(new_report).exec_with_returning(&txn).await?;\n\
                reports::Entity::update(active).exec(db).await?;\n\
                reports::Entity::delete_by_id(id).exec(db).await?;\n\
                let txn = db.begin().await?;\n\
                use sea_orm::TransactionTrait;\n\
                let summary = reads::report_summary(id);\n";
    let found = route_write_offences(text);
    for shape in ROUTE_WRITE_SHAPES.iter().copied() {
        assert!(
            found.iter().any(|offence| offence.contains(shape)),
            "{shape} is not caught: {found:?}"
        );
    }
    // One offence per shape: the line that owns neither a write nor a transaction
    // is the control, and is reported not at all.
    assert_eq!(
        found.len(),
        ROUTE_WRITE_SHAPES.len(),
        "every shape is reported once: {found:?}"
    );
    let quiet = line_holding(text, "report_summary");
    assert!(
        !found
            .iter()
            .any(|offence| offence.starts_with(&format!("{quiet}: "))),
        "a line owning no write is reported: {found:?}"
    );
}

/// The one file that states the supported PostgreSQL major.
///
/// It is the only place the number appears as a decision.
const POSTGRES_VERSION_FILE: &str = ".github/postgres-version";

/// How a consumer of the supported PostgreSQL major may state it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum VersionRule {
    /// Reads the version file itself, so it must spell no version at all.
    Derived,
    /// States the version for a platform or human reader, which must agree with the file.
    Stated,
}

/// The consumers of the version decision outside `.github/workflows/`, each with
/// the rule it is held to.
const VERSION_CONSUMERS: &[(&str, VersionRule)] = &[
    (
        ".github/actions/runner-postgres/action.yml",
        VersionRule::Derived,
    ),
    ("CONTRIBUTING.md", VersionRule::Stated),
    (
        "crates/flakeradar-test-support/src/postgres.rs",
        VersionRule::Derived,
    ),
    ("docker-compose.yml", VersionRule::Stated),
    ("docs/deployment.md", VersionRule::Stated),
    (
        "frontend/e2e/scripts/start-mock-install.mjs",
        VersionRule::Derived,
    ),
];

/// The spellings of a PostgreSQL major the check reads, each with the needle that finds it
/// in a line. Every needle and every digit is ASCII while prose is not, so the needles are
/// matched against a lowercased copy of the line and written lowercase here. The needle
/// ends in the character that tells the spellings apart: `postgres:` is an image reference,
/// `postgres-version:` the action input, and the two that end in a space a sentence naming
/// a version.
const VERSION_SPELLINGS: &[(&str, &str)] = &[
    ("postgres-version", "postgres-version:"),
    ("postgres-image", "postgres:"),
    ("postgresql", "postgresql "),
    ("postgres", "postgres "),
];

/// The supported PostgreSQL major, as the one file that decides it spells it.
fn postgres_major() -> String {
    std::fs::read_to_string(workspace_root().join(POSTGRES_VERSION_FILE))
        .expect(".github/postgres-version exists, as every consumer reads it")
        .trim()
        .to_string()
}

/// The version the spelling `needle` names in the lowercased `line`, if it names one.
///
/// A quote or spaces may sit between the spelling and the digits, which is how the
/// `action-setup-postgres` input writes `postgres-version: "19"`. Anything else between
/// them means the line spells no version, which is what keeps the derived spellings quiet:
/// `concat!("postgres:", env!(…))` names no digit, a `postgresql://` URL puts a `/` after
/// the colon, and `postgres-version: ${{ … }}` an expression.
fn spelled_version(line: &str, needle: &str) -> Option<String> {
    let mut from = 0;
    while let Some(offset) = line.get(from..).and_then(|rest| rest.find(needle)) {
        let after = from + offset + needle.len();
        let tail = line.get(after..).unwrap_or_default();
        let digits = tail.trim_start_matches(['"', ' ']);
        let version: String = digits.chars().take_while(char::is_ascii_digit).collect();
        if !version.is_empty() {
            return Some(version);
        }
        from = after;
    }
    None
}

/// Every line of `text` that names a PostgreSQL major, each naming the file, the line, the
/// spelling and the line itself.
///
/// A file that derives the version ([`VersionRule::Derived`]) is reported for naming any
/// major at all, including the file's own, because it has the file to read; a file under
/// [`VersionRule::Stated`] is reported only for naming a major other than `major`.
fn version_violations(name: &str, text: &str, major: &str, rule: VersionRule) -> Vec<String> {
    let mut violations = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let lowered = line.to_lowercase();
        for (tag, needle) in VERSION_SPELLINGS.iter().copied() {
            let Some(version) = spelled_version(&lowered, needle) else {
                continue;
            };
            if rule == VersionRule::Derived || version != major {
                violations.push(format!("{name}:{}: {tag}: {}", number + 1, line.trim()));
            }
        }
    }
    violations
}

/// Whether the version file's content is a bare major: nonempty ASCII digits and nothing
/// else, so every consumer can splice or read it without parsing prose.
fn is_bare_major(stated: &str) -> bool {
    !stated.is_empty() && stated.chars().all(|ch| ch.is_ascii_digit())
}

/// Whether `path` names a GitHub Actions workflow file.
fn is_workflow_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|kind| kind == "yml" || kind == "yaml")
}

/// The names of every workflow file under `.github/workflows/`, from the workspace root,
/// sorted so a report is stable. A new workflow is scanned without anyone adding it here.
fn workflow_files() -> Vec<String> {
    let mut found = Vec::new();
    let directory = workspace_root().join(".github/workflows");
    for entry in std::fs::read_dir(&directory).expect(".github/workflows/ is a directory") {
        let path = entry.expect("a directory entry").path();
        if is_workflow_file(&path) {
            let name = path
                .strip_prefix(workspace_root())
                .expect("the workflow sits under the workspace root")
                .to_string_lossy()
                .into_owned();
            found.push(name);
        }
    }
    found.sort();
    found
}

/// Every consumer agrees with the PostgreSQL major in `.github/postgres-version`.
///
/// No workflow, Compose file, source file or docs page names another major, and
/// the files that can read the decision name none.
#[test]
fn every_consumer_states_the_supported_postgres_major() {
    let major = postgres_major();
    // Nothing is agreed with unless the decision itself is well formed.
    assert!(
        is_bare_major(&major),
        "{POSTGRES_VERSION_FILE} must hold a bare PostgreSQL major, found {major:?}"
    );
    let mut files: Vec<(String, VersionRule)> = VERSION_CONSUMERS
        .iter()
        .map(|(name, rule)| ((*name).to_string(), *rule))
        .collect();
    files.extend(
        workflow_files()
            .into_iter()
            .map(|name| (name, VersionRule::Stated)),
    );
    files.sort();
    let mut offenders = Vec::new();
    for (name, rule) in &files {
        let text = std::fs::read_to_string(workspace_root().join(name))
            .unwrap_or_else(|_| panic!("{name} is a consumer of the supported major"));
        offenders.extend(version_violations(name, &text, &major, *rule));
    }
    assert!(
        offenders.is_empty(),
        "these lines name a PostgreSQL major other than the `{POSTGRES_VERSION_FILE}` file's \
         (`{major}`), or spell one in a file that reads that file:\n{}",
        offenders.join("\n")
    );
}

/// The one file that decides the supported major holds nothing but that decision: a bare
/// major, so every consumer can splice or read it without parsing prose.
#[test]
fn the_version_file_holds_a_bare_major() {
    let stated = postgres_major();
    assert!(
        is_bare_major(&stated),
        "{POSTGRES_VERSION_FILE} must hold a bare PostgreSQL major, found {stated:?}"
    );
}

/// Each spelling the version check is named for, fed through it with a major the decision
/// file does not hold, and reported with its file and line. The derived spelling — a file
/// that reads the decision — is held to the stricter rule, and the lookalikes that name no
/// version stay quiet.
#[test]
fn each_version_spelling_is_reported_with_its_file_and_line() {
    let major = postgres_major();
    // A major no consumer may name, built from the file's so this test spells none of its
    // own: `19` becomes `191`.
    let other = format!("{major}1");
    let cases = [
        (
            ".github/workflows/probe.yml",
            format!("    image: postgres:{other}-alpine\n"),
            "postgres-image",
        ),
        (
            ".github/workflows/probe.yml",
            format!("    postgres-version: \"{other}\"\n"),
            "postgres-version",
        ),
        (
            "docs/deployment.md",
            format!("- The database is PostgreSQL {other}, which Compose ships.\n"),
            "postgresql",
        ),
        (
            "CONTRIBUTING.md",
            format!("    Run a Postgres {other} server for the suite.\n"),
            "postgres",
        ),
    ];
    for (name, text, tag) in cases {
        let line = line_holding(&text, &other);
        assert_eq!(
            version_violations(name, &text, &major, VersionRule::Stated),
            vec![format!("{name}:{line}: {tag}: {}", text.trim())],
            "the {tag} spelling of another major is not reported with its file and line"
        );
    }
    // The stricter rule for a file that can read the decision: here even the file's own
    // major is a violation, because the version is derived rather than stated.
    let source = "crates/flakeradar-test-support/src/postgres.rs";
    let derived_text = format!("    image: postgres:{major}-alpine\n");
    assert_eq!(
        version_violations(source, &derived_text, &major, VersionRule::Derived),
        vec![format!(
            "{source}:1: postgres-image: {}",
            derived_text.trim()
        )],
        "a derived file that spells the file's own major is still reported"
    );
    // The controls: the file's own major, a connection URL, an action expression and an
    // image reference built from the decision all name no version, so none is reported —
    // not even under the stricter rule of a file that reads the decision.
    let workflow = ".github/workflows/probe.yml";
    for (name, text, rule) in [
        (
            workflow,
            format!("    image: postgres:{major}-alpine\n"),
            VersionRule::Stated,
        ),
        (
            workflow,
            "    FLAKERADAR_TEST_DATABASE_URL: \
             postgresql://flakeradar:flakeradar@localhost:5432/flakeradar\n"
                .to_string(),
            VersionRule::Stated,
        ),
        (
            workflow,
            "    postgres-version: ${{ steps.postgres.outputs.major }}\n".to_string(),
            VersionRule::Stated,
        ),
        (
            source,
            "const IMAGE: &str = concat!(\"postgres:\", env!(\"FLAKERADAR_POSTGRES_MAJOR\"), \
             \"-alpine\");\n"
                .to_string(),
            VersionRule::Derived,
        ),
    ] {
        let violations = version_violations(name, &text, &major, rule);
        assert!(
            violations.is_empty(),
            "a line that names no version other than the file's is reported: {violations:?}"
        );
    }
}

/// The workflow scan covers `.yaml` files as well as `.yml`.
///
/// A `.yaml` workflow naming another major is reported with its file and line.
#[test]
fn yaml_workflows_are_scanned_for_version_drift() {
    for name in [
        ".github/workflows/extra.yml",
        ".github/workflows/extra.yaml",
    ] {
        assert!(is_workflow_file(Path::new(name)), "{name} is a workflow");
    }
    assert!(!is_workflow_file(Path::new(".github/workflows/notes.md")));

    let major = postgres_major();
    let other = format!("{major}1");
    let name = ".github/workflows/extra.yaml";
    let text = format!("    image: postgres:{other}-alpine\n");
    assert_eq!(
        version_violations(name, &text, &major, VersionRule::Stated),
        vec![format!("{name}:1: postgres-image: {}", text.trim())],
        "a .yaml workflow naming another major is reported with its file and line"
    );
}

/// No request handler, resolver or open-route table may construct the internal
/// `Caller::system()`: only server work with no request may use it.
#[test]
fn no_request_handler_or_resolver_can_reach_caller_system() {
    let offenders: Vec<String> = sources()
        .into_iter()
        .filter(|(name, text)| {
            (name.starts_with("crates/flakeradar/src/routes/")
                || name.starts_with("crates/flakeradar/src/mcp/")
                || matches!(
                    name.as_str(),
                    "crates/flakeradar/src/caller.rs"
                        | "crates/flakeradar/src/middleware.rs"
                        | "crates/flakeradar/src/open.rs"
                ))
                && text.contains("Caller::system")
        })
        .map(|(name, _)| name)
        .collect();
    assert!(
        offenders.is_empty(),
        "these request paths can reach Caller::system():\n{}",
        offenders.join("\n")
    );
}

/// Whether `path` is one of the file kinds that may publish a database port.
///
/// Markdown documentation, shell scripts, GitHub workflows and actions, Compose
/// files, and JavaScript or TypeScript sources are scanned.
fn is_publish_scan_file(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|kind| kind.to_str())
        .unwrap_or_default();
    let name = path
        .file_name()
        .and_then(|file| file.to_str())
        .unwrap_or_default();
    matches!(
        extension,
        "md" | "sh" | "mjs" | "js" | "ts" | "tsx" | "yml" | "yaml"
    ) || name.starts_with("docker-compose")
        || name.starts_with("compose")
}

/// Every file under the workspace that may publish PostgreSQL, except build and
/// dependency directories.
fn publish_scan_files() -> Vec<(String, String)> {
    let root = workspace_root();
    let mut found = Vec::new();
    publish_visit(&root, &root, &mut found);
    found.sort();
    found
}

/// The publish-scan walk: symlinks are skipped, not followed and not read.
fn publish_visit(directory: &Path, root: &Path, found: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(directory).expect("the tree is readable") {
        let entry = entry.expect("a directory entry");
        // A symlink is neither followed nor read: `site/` links into
        // `docs/` and `CONTEXT.md` (scanned at their real paths) and into
        // `target/` (absent on a fresh checkout, where the link dangles).
        if entry
            .file_type()
            .expect("a directory entry has a type")
            .is_symlink()
        {
            continue;
        }
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|file| file.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if matches!(
                name,
                "target"
                    | ".git"
                    | "node_modules"
                    | "dist"
                    | "test-results"
                    | "playwright-report"
                    | ".venv"
            ) {
                continue;
            }
            publish_visit(&path, root, found);
        } else if is_publish_scan_file(&path) {
            let text = std::fs::read_to_string(&path).expect("a scanned file is readable");
            let relative = path
                .strip_prefix(root)
                .expect("the file sits under the workspace root")
                .to_string_lossy()
                .into_owned();
            found.push((relative, text));
        }
    }
}

/// The positions and lengths of `-p` and `--publish` flags in one line.
fn publish_markers(line: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for (needle, len) in [("--publish", "--publish".len()), ("-p", "-p".len())] {
        let mut from = 0;
        while let Some(offset) = line.get(from..).and_then(|rest| rest.find(needle)) {
            let at = from + offset;
            let before = line.get(..at).and_then(|text| text.chars().next_back());
            let after = line.get(at + len..).and_then(|text| text.chars().next());
            let before_ok = before
                .is_none_or(|ch| ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | '(' | '['));
            let after_ok = after.is_none_or(|ch| {
                ch.is_whitespace() || matches!(ch, '=' | '"' | '\'' | '`' | ',' | '\\')
            });
            if before_ok && after_ok {
                found.push((at, len));
            }
            from = at + len;
        }
    }
    found.sort_unstable();
    found
}

/// The first argument after a flag, with surrounding quotes and punctuation removed.
fn first_argument(rest: &str) -> Option<&str> {
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=').map_or(rest, str::trim_start);
    let rest = rest.trim_start_matches(['"', '\'', '`', ',', ';']);
    let spec = rest
        .split(|ch: char| {
            ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | ',' | ';' | '\\' | ']' | ')')
        })
        .next()
        .unwrap_or_default();
    (!spec.is_empty()).then_some(spec)
}

/// The argument of a flag whose value sits on the next non-empty line.
fn following_argument(lines: &[&str], start: usize) -> Option<String> {
    for line in lines.iter().skip(start) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "\\" {
            continue;
        }
        return first_argument(trimmed).map(str::to_owned);
    }
    None
}

/// Every `-p` or `--publish` argument in `text`, with its 1-based line number.
fn publish_flag_specs(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        for (at, len) in publish_markers(line) {
            let rest = line.get(at + len..).unwrap_or_default();
            let spec = first_argument(rest)
                .map(str::to_owned)
                .or_else(|| following_argument(&lines, index + 1));
            if let Some(spec) = spec {
                found.push((index + 1, spec));
            }
        }
    }
    found
}

/// Every short-syntax port entry under a `ports:` key, with its 1-based line.
fn compose_port_specs(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    let mut ports_indent: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len().saturating_sub(line.trim_start().len());
        if let Some(base) = ports_indent {
            if indent <= base {
                ports_indent = None;
            } else {
                if let Some(item) = trimmed.strip_prefix('-')
                    && let Some(spec) = first_argument(item)
                {
                    found.push((index + 1, spec.to_owned()));
                }
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("ports:") {
            let rest = rest.trim();
            if rest.is_empty() {
                ports_indent = Some(indent);
            } else if let Some(inner) = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
                for part in inner.split(',') {
                    if let Some(spec) = first_argument(part.trim()) {
                        found.push((index + 1, spec.to_owned()));
                    }
                }
            }
        }
    }
    found
}

/// Whether a publish spec names a loopback host.
fn is_loopback_publish_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// Splits a Docker publish spec into its host IP and container port.
fn publish_spec_host_and_port(spec: &str) -> Option<(Option<&str>, &str)> {
    let spec = spec.split('/').next().unwrap_or(spec);
    if let Some(rest) = spec.strip_prefix('[') {
        let (host, after) = rest.split_once("]:")?;
        let (_host_port, container) = after.rsplit_once(':')?;
        return Some((Some(host), container));
    }
    let mut parts = spec.rsplitn(3, ':');
    let container = parts.next()?;
    let second = parts.next();
    let host = match (second, parts.next()) {
        (None, _) | (Some(_), None) => None,
        (Some(_), Some(host)) => Some(host),
    };
    Some((host, container))
}

/// Whether `spec` publishes PostgreSQL on every interface or a non-loopback host.
fn publishes_postgres_without_loopback(spec: &str) -> bool {
    let spec = spec.trim().trim_matches(['"', '\'', '`']);
    // A bare `-p 8080` is another tool's port option; Docker's mapping has a colon.
    if !spec.contains(':') {
        return false;
    }
    let Some((host, container)) = publish_spec_host_and_port(spec) else {
        return false;
    };
    let container = container.trim();
    let postgres = container == "5432" || container == "5432-5432" || container.contains('$');
    postgres && host.is_none_or(|host| !is_loopback_publish_host(host))
}

/// Lines of `text` that publish port 5432 without a loopback address.
fn published_5432_without_loopback(name: &str, text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut specs = publish_flag_specs(text);
    specs.extend(compose_port_specs(text));
    specs.sort_by_key(|(line, _)| *line);
    let mut violations = Vec::new();
    for (line_number, spec) in specs {
        if publishes_postgres_without_loopback(&spec) {
            let line = lines
                .get(line_number.saturating_sub(1))
                .copied()
                .unwrap_or_default();
            violations.push(format!("{name}:{line_number}: {}", line.trim()));
        }
    }
    violations
}

/// No scanned document, script, workflow, action, Compose file or web source
/// publishes PostgreSQL on every interface.
#[test]
fn published_database_ports_stay_on_loopback() {
    let offenders: Vec<String> = publish_scan_files()
        .into_iter()
        .flat_map(|(name, text)| published_5432_without_loopback(&name, &text))
        .collect();
    assert!(
        offenders.is_empty(),
        "these published PostgreSQL ports are not on loopback:\n{}",
        offenders.join("\n")
    );
}

/// The publish scan covers scripts, workflows, actions, Compose files and web
/// sources, and leaves unrelated files alone.
#[test]
fn publish_scan_covers_scripts_workflows_actions_compose_and_web_sources() {
    for name in [
        "scripts/smoke.sh",
        ".github/workflows/ci.yml",
        ".github/actions/test-postgres/action.yml",
        "actions/report/action.yml",
        "docker-compose.yml",
        "compose.yaml",
        "frontend/e2e/scripts/start-mock-install.mjs",
        "frontend/playwright.config.ts",
        "frontend/vite.config.js",
    ] {
        assert!(
            is_publish_scan_file(Path::new(name)),
            "{name} is not scanned"
        );
    }
    for name in [
        "crates/flakeradar/src/settings.rs",
        "frontend/package.json",
        "Cargo.lock",
    ] {
        assert!(!is_publish_scan_file(Path::new(name)), "{name} is scanned");
    }
}

/// A symlink is not read: `site/` links into `target/`, which does not exist
/// on a fresh checkout, and the scan must not fail there.
#[cfg(unix)]
#[test]
fn publish_scan_skips_symlinks() {
    let root = std::env::temp_dir().join(format!("flakeradar-publish-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("the fixture directory is writable");
    std::fs::write(
        root.join("real.md"),
        "docker run -p 127.0.0.1:5432:5432 db\n",
    )
    .expect("the fixture file is writable");
    std::os::unix::fs::symlink(root.join("absent"), root.join("dangling.md"))
        .expect("the dangling symlink is created");
    let mut found = Vec::new();
    publish_visit(&root, &root, &mut found);
    std::fs::remove_dir_all(&root).expect("the fixture directory is removed");
    assert_eq!(
        found
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["real.md"],
        "the dangling symlink must not be read"
    );
}

/// Every shape of a published database port that leaves loopback is reported.
#[test]
fn publish_flag_fixtures_are_reported() {
    let cases: [(&str, usize); 12] = [
        ("docker run -p 5432:5432 postgres\n", 1),
        ("docker run --publish 0.0.0.0:5432:5432 postgres\n", 1),
        ("docker run --publish=5432:5432 postgres\n", 1),
        ("docker run -p ${PG_PORT}:5432 postgres\n", 1),
        ("docker run --publish \"$PG_PORT:5432\" postgres\n", 1),
        (
            "docker run \\\n  -p \\\n  ${PG_PORT}:5432 \\\n  postgres\n",
            1,
        ),
        ("docker run -p 127.0.0.1:${PG_PORT}:5432 postgres\n", 0),
        (
            "docker run --publish \"127.0.0.1:$PG_PORT:5432\" postgres\n",
            0,
        ),
        ("docker run -p 127.0.0.1:5432:5432 postgres\n", 0),
        ("docker run --publish [::1]:5432:5432 postgres\n", 0),
        ("docker run -p localhost:5432:5432 postgres\n", 0),
        ("docker run -p 8000:8000 app\n", 0),
    ];
    for (fixture, expected) in cases {
        assert_eq!(
            published_5432_without_loopback("scripts/x.sh", fixture).len(),
            expected,
            "{fixture:?} was not reported as {expected}"
        );
    }
}

/// A Compose `ports:` entry that leaves loopback is reported, and one on
/// loopback is not.
#[test]
fn compose_port_fixtures_are_reported() {
    let unsafe_compose =
        "services:\n  db:\n    image: postgres\n    ports:\n      - \"${PG_PORT}:5432\"\n";
    assert_eq!(
        published_5432_without_loopback("docker-compose.yml", unsafe_compose).len(),
        1,
        "a Compose port entry without a loopback host is reported"
    );
    let inline = "services:\n  db:\n    ports: [\"5432:5432\"]\n";
    assert_eq!(
        published_5432_without_loopback("compose.yaml", inline).len(),
        1,
        "an inline Compose port entry without a loopback host is reported"
    );
    let safe_compose = "services:\n  db:\n    image: postgres\n    ports:\n      - \"127.0.0.1:${PG_PORT}:5432\"\n";
    assert!(
        published_5432_without_loopback("docker-compose.yml", safe_compose).is_empty(),
        "a Compose port entry on loopback is reported"
    );
}

/// The removed authentication settings are not named in the security policy.
#[test]
fn security_policy_names_no_removed_authentication_setting() {
    let path = workspace_root().join("SECURITY.md");
    let text = std::fs::read_to_string(&path).expect("SECURITY.md is readable");
    for removed in ["FLAKERADAR_API_TOKEN", "FLAKERADAR_ALLOW_INSECURE"] {
        assert!(
            !text.contains(removed),
            "SECURITY.md names the removed setting {removed}"
        );
    }
}
