//! Repo, Project and Project-root naming rules.
//!
//! A Repo is a lowercase path of two or more parts, such as `owner/name` or
//! `group/subgroup/app`, a Project is a lowercase name unique within its Repo
//! (`default` when omitted), and a Provider is a short lowercase label such as
//! `github`. See `CONTEXT.md` and ADR 0001.

// Rust guideline compliant 2026-07-21

use std::sync::LazyLock;

use regex::Regex;

use crate::text::strip_wire_whitespace;

/// The Project name used when a Report names none.
pub const DEFAULT_PROJECT: &str = "default";

/// Compiles a naming rule, refusing to run with a broken pattern.
#[expect(
    clippy::expect_used,
    reason = "the patterns are literals in this file, so a pattern that does not \
              compile is a programming error and must stop the process"
)]
fn naming_rule(pattern: &str) -> Regex {
    Regex::new(pattern).expect("naming rule compiles")
}

/// A Repo name is two or more lowercase parts separated by one slash each.
static REPO_RE: LazyLock<Regex> = LazyLock::new(|| naming_rule("^[a-z0-9_.-]+(?:/[a-z0-9_.-]+)+$"));

/// The longest a Repo name may be, in code points.
///
/// It is the width of `repos.name`, so a longer value cannot be stored: the
/// request validator answers the 422 that names the field before this rule sees
/// the text, and the rule is what refuses a name that reaches it any other way.
/// Widening it is a schema change, not a constant change; narrowing it would
/// refuse a real Repo path that every stored Report already carries. The
/// ingest, read and MCP routes reach it through `NAME_MAX`, which states the same
/// bound as the published contract.
const REPO_MAX: usize = 255;

/// A Project name is a short lowercase label.
static PROJECT_RE: LazyLock<Regex> = LazyLock::new(|| naming_rule("^[a-z0-9_.-]{1,100}$"));

/// A Provider name is a short lowercase identifier without dots.
static PROVIDER_RE: LazyLock<Regex> = LazyLock::new(|| naming_rule("^[a-z0-9_-]{1,32}$"));

/// A Repo, Project, Project-root or Provider name the server cannot accept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    /// The Repo is not a lowercase path of two or more parts.
    #[error("repo must look like 'owner/name' or 'group/subgroup/name', got '{raw}'")]
    Repo {
        /// The value as it was given, before normalizing.
        raw: String,
    },
    /// The Project name is not 1–100 lowercase characters.
    #[error("project must be 1-100 chars of a-z, 0-9, '.', '_' or '-', got '{raw}'")]
    Project {
        /// The value as it was given, before normalizing.
        raw: String,
    },
    /// The Project root climbs out of the Repo.
    #[error("root must not contain '..', got '{raw}'")]
    Root {
        /// The value as it was given, before normalizing.
        raw: String,
    },
    /// The Provider name is not 1–32 lowercase characters.
    #[error("provider must be 1-32 chars of a-z, 0-9, '_' or '-', got '{raw}'")]
    Provider {
        /// The value as it was given, before normalizing.
        raw: String,
    },
}

/// Normalizes a Repo name to a lowercase path of two or more parts.
///
/// # Errors
///
/// Returns [`IdentityError::Repo`] when the value will not fit the `repos.name`
/// column, does not match two or more parts, or has a `.` or `..` part.
///
/// # Examples
///
/// ```
/// assert_eq!(
///     flakeradar_core::identity::normalize_repo("  Acme/App ").unwrap(),
///     "acme/app"
/// );
/// assert_eq!(
///     flakeradar_core::identity::normalize_repo("Group/Sub/App").unwrap(),
///     "group/sub/app"
/// );
/// ```
pub fn normalize_repo(raw: &str) -> Result<String, IdentityError> {
    let value = strip_wire_whitespace(raw).to_lowercase();
    let valid =
        value.chars().count() <= REPO_MAX && REPO_RE.is_match(&value) && !has_dot_part(&value);
    if !valid {
        return Err(IdentityError::Repo {
            raw: raw.to_owned(),
        });
    }
    Ok(value)
}

/// Whether a slash-separated name has a `.` or `..` part.
///
/// A percent-encoded link or API path cannot make such a part safe, so the
/// naming rules refuse it before it reaches a URL.
#[must_use]
pub fn has_dot_part(value: &str) -> bool {
    value.split('/').any(|part| part == "." || part == "..")
}

/// Normalizes a Project name, falling back to [`DEFAULT_PROJECT`].
///
/// # Errors
///
/// Returns [`IdentityError::Project`] when the value is not 1–100 characters of
/// `a-z`, `0-9`, `.`, `_` or `-`.
///
/// # Examples
///
/// ```
/// assert_eq!(flakeradar_core::identity::normalize_project(None).unwrap(), "default");
/// assert_eq!(flakeradar_core::identity::normalize_project(Some(" Backend ")).unwrap(), "backend");
/// ```
pub fn normalize_project(raw: Option<&str>) -> Result<String, IdentityError> {
    let given = raw.unwrap_or_default();
    let value = strip_wire_whitespace(given).to_lowercase();
    let value = if value.is_empty() {
        DEFAULT_PROJECT.to_owned()
    } else {
        value
    };
    if !PROJECT_RE.is_match(&value) {
        return Err(IdentityError::Project {
            raw: given.to_owned(),
        });
    }
    Ok(value)
}

/// Normalizes a Project root into a Repo-relative path.
///
/// `None` means "not sent", so the Project's root stays as it is; an empty
/// string means the Repo root.
///
/// # Errors
///
/// Returns [`IdentityError::Root`] when a `..` segment would climb out of the
/// Repo.
///
/// # Examples
///
/// ```
/// assert_eq!(flakeradar_core::identity::normalize_root(None).unwrap(), None);
/// assert_eq!(
///     flakeradar_core::identity::normalize_root(Some("./frontend/")).unwrap(),
///     Some("frontend".to_owned())
/// );
/// ```
pub fn normalize_root(raw: Option<&str>) -> Result<Option<String>, IdentityError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut value = strip_wire_whitespace(raw);
    while let Some(rest) = value.strip_prefix("./") {
        value = rest;
    }
    let value = value.trim_matches('/');
    if value.split('/').any(|segment| segment == "..") {
        return Err(IdentityError::Root {
            raw: raw.to_owned(),
        });
    }
    Ok(Some(value.to_owned()))
}

/// Normalizes a Provider name to its lowercase label.
///
/// # Errors
///
/// Returns [`IdentityError::Provider`] when the value is not 1–32 characters of
/// `a-z`, `0-9`, `_` or `-`.
///
/// # Examples
///
/// ```
/// assert_eq!(flakeradar_core::identity::normalize_provider(" GitHub ").unwrap(), "github");
/// ```
pub fn normalize_provider(raw: &str) -> Result<String, IdentityError> {
    let value = strip_wire_whitespace(raw).to_lowercase();
    if !PROVIDER_RE.is_match(&value) {
        return Err(IdentityError::Provider {
            raw: raw.to_owned(),
        });
    }
    Ok(value)
}
