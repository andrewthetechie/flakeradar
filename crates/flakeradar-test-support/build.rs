//! Publishes the supported PostgreSQL major to the crate at compile time.
//!
//! `.github/postgres-version` at the repository root is where the supported
//! PostgreSQL major is decided. Cargo never looks outside the package,
//! so this script reads that file and hands the value to the crate as
//! `FLAKERADAR_POSTGRES_MAJOR`; `src/postgres.rs` builds its container image
//! from it with `concat!`, which keeps the image a `const`.
//!
//! A missing or non-numeric file fails the build naming the path: defaulting to
//! some major would let a typo send the local test suite to a database other than
//! the one CI certified.

// Rust guideline compliant 2026-07-21

use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The file that states the supported major, relative to this crate.
const VERSION_FILE: &str = "../../.github/postgres-version";

fn main() {
    // Cargo reads a build script's instructions from standard output, so this
    // writes them with `writeln!` exactly as `crates/flakeradar/build.rs` does;
    // a message that is not an instruction goes out as `cargo::error=`, which is
    // how a script fails a build while still exiting cleanly enough for cargo to
    // have read it.
    let emit = |line: &str| {
        let _ = writeln!(std::io::stdout(), "{line}");
    };
    // A build script that names any dependency of its own stops cargo's default
    // "rerun on any change in the package", so the script names itself and the
    // file it reads.
    emit("cargo:rerun-if-changed=build.rs");
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(VERSION_FILE);
    emit(&format!("cargo:rerun-if-changed={}", path.display()));
    match read_major(&path) {
        Ok(major) => emit(&format!(
            "cargo:rustc-env=FLAKERADAR_POSTGRES_MAJOR={major}"
        )),
        Err(reason) => emit(&format!(
            "cargo::error={} {reason}: it must state the supported PostgreSQL major on one \
             line, digits only",
            path.display()
        )),
    }
}

/// Reads the PostgreSQL major version from `path`.
///
/// Accepts only a nonempty run of ASCII digits, and describes the problem with
/// the file otherwise.
fn read_major(path: &Path) -> Result<String, String> {
    let raw = std::fs::read_to_string(path).map_err(|error| format!("cannot be read ({error})"))?;
    // The file conventionally ends with a newline, which is not part of the
    // major; a value still holding whitespace would not pass the digit check.
    let major = raw.trim();
    if major.is_empty() {
        return Err("is empty".to_owned());
    }
    if !major.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!(
            "holds {major:?}, which is not an ASCII digit string"
        ));
    }
    Ok(major.to_owned())
}
