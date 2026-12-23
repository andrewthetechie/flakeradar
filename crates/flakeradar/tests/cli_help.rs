//! The command-line help, compared whole with a committed text snapshot.
//!
//! The documentation site renders `tests/fixtures/cli-help.txt` on its
//! command-line page, so a changed flag, subcommand or help text shows up
//! as a diff of the snapshot file. The version is replaced by `<version>`,
//! so a version bump changes no snapshot.
//!
//! Like every snapshot here, the file is written by
//! `FLAKERADAR_RECORD_SNAPSHOTS=1`, never by hand.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test that cannot render or read its snapshot has failed"
)]

use std::path::{Path, PathBuf};

use clap::CommandFactory;
use flakeradar::cli::Cli;

/// The snapshot the documentation site renders.
const SNAPSHOT: &str = "tests/fixtures/cli-help.txt";

/// The path of `relative`, which is relative to this crate's directory.
fn crate_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// Whether this run rewrites the snapshot instead of checking it.
fn recording() -> bool {
    std::env::var(flakeradar_test_support::RECORD_VARIABLE).as_deref() == Ok("1")
}

/// The help text of one command, with this build's version hidden.
fn rendered(command: &mut clap::Command) -> String {
    let mut text = String::new();
    for line in command.render_help().to_string().lines() {
        text.push_str(&line.replace(env!("CARGO_PKG_VERSION"), "<version>"));
        text.push('\n');
    }
    text
}

/// Appends the help of `command` and of every subcommand below it to `text`,
/// each under its own heading. `help` is clap's own subcommand and is left
/// out, so a subcommand added later is recorded here without a code change.
fn push_help(command: &clap::Command, path: &[&str], text: &mut String) {
    let heading = std::iter::once("flakeradar")
        .chain(path.iter().copied())
        .chain(std::iter::once("--help"))
        .collect::<Vec<_>>()
        .join(" ");
    text.push('\n');
    text.push_str(&heading);
    text.push_str("\n\n");
    text.push_str(&rendered(&mut command.clone()));
    for sub in command.get_subcommands() {
        if sub.get_name() == "help" {
            continue;
        }
        let mut below = path.to_vec();
        below.push(sub.get_name());
        push_help(sub, &below, text);
    }
}

/// The whole help output a reader of the site sees.
fn all_help() -> String {
    let mut text = String::new();
    push_help(&Cli::command(), &[], &mut text);
    text
}

#[test]
fn the_cli_help_matches_its_snapshot() {
    let actual = all_help();
    let path = crate_path(SNAPSHOT);
    if recording() {
        std::fs::write(&path, &actual).expect("the snapshot is writable");
        return;
    }
    let recorded = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    assert_eq!(
        recorded,
        actual,
        "{} no longer matches. Rewrite it with {}=1 and review the diff",
        path.display(),
        flakeradar_test_support::RECORD_VARIABLE,
    );
}

/// Every subcommand of the live CLI has its own heading in the snapshot, so
/// a renamed, moved or dropped subcommand cannot leave stale help on the
/// site.
#[test]
fn the_snapshot_covers_every_subcommand() {
    let text = std::fs::read_to_string(crate_path(SNAPSHOT)).expect("the snapshot is readable");
    for sub in Cli::command().get_subcommands() {
        let name = sub.get_name();
        assert!(
            text.contains(&format!("flakeradar {name} --help")),
            "the snapshot holds no help for {name}"
        );
    }
    for action in ["create", "reset-password"] {
        assert!(
            text.contains(&format!("flakeradar admin {action} --help")),
            "the snapshot holds no help for admin {action}"
        );
    }
}
