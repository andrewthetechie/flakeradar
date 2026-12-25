//! The small pure helpers the queries and the DTOs share.
//!
//! Each one is a rule the queries and the DTOs both read: the tier a score falls
//! in, whether a Test is broken, the trend arrow, LIKE escaping, Forge URLs and
//! the Report body digest. They live here so the routes, the MCP tools and the
//! processors cannot answer differently about the same row.

// Rust guideline compliant 2026-07-21

use std::fmt::Write as _;

use sha2::{Digest as _, Sha256};

use crate::identity::normalize_repo;
use crate::model::{Tier, Trend};
use crate::text::strip_wire_whitespace;
use crate::tracker::{ForgeKind, TrackerKind};
use crate::types::Score;

/// The age, in days, of the Score history point a trend is measured from.
///
/// A trend compares today's score against the score two weeks ago, which is long
/// enough to see past one bad afternoon and short enough that a fix shows up.
/// The frontend shows the same arrow for the same reason, and the leaderboard's
/// `trend` field is this comparison: widening it flattens every arrow, narrowing
/// it makes one bad day read as a worsening Test.
pub const TREND_DAYS: i64 = 14;

/// The score movement that counts as a trend rather than noise.
///
/// A Flakiness score moves whenever one Execution flips, and the smallest useful
/// move of a rounded score is 0.0001, so anything nonzero would call noise a
/// trend. Five points is about one flip in a window of 20 Executions, which is
/// the smallest move worth an arrow. Raising it hides a Test getting worse;
/// lowering it makes every arrow flicker between runs.
pub const TREND_DELTA: f64 = 0.05;

/// Returns `value` when it is an absolute `http` or `https` URL, otherwise empty.
///
/// A Job's CI URL is rendered as a link by the dashboard and returned to REST and
/// MCP clients. Any other scheme, such as `javascript:` or `data:`, is dropped so
/// the stored and served value can only be followed as a web link.
#[must_use]
pub fn job_url(value: &str) -> String {
    let trimmed = strip_wire_whitespace(value);
    match url::Url::parse(trimmed) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => trimmed.to_owned(),
        _ => String::new(),
    }
}

/// The Flakiness tier a row is in.
///
/// A row whose flaky state is set is flaky; a score above zero is suspect; zero
/// is stable. `flaky` is the row's `flaky_since IS NOT NULL`, which [`next_flaky_since`]
/// moves at the two thresholds and nowhere in between, so a score that drifts back
/// under the Flake threshold does not un-flaky a row by itself. The score still
/// separates suspect from stable, because a row that was never flaky has nothing
/// stored. The score is a [`Score`], not a bare number, so a caller cannot hand
/// the state where the score belongs.
///
/// # Examples
///
/// ```
/// use flakeradar_core::{helpers::tier_for, model::Tier, types::Score};
///
/// let score = |value| Score::new(value).expect("a score");
/// // A stored flaky state is flaky even at a score below the Flake threshold.
/// assert_eq!(tier_for(score(0.25), true), Tier::Flaky);
/// // No stored state: a score above zero is suspect.
/// assert_eq!(tier_for(score(0.30), false), Tier::Suspect);
/// assert_eq!(tier_for(Score::ZERO, false), Tier::Stable);
/// ```
#[must_use]
pub fn tier_for(score: Score, flaky: bool) -> Tier {
    if flaky {
        Tier::Flaky
    } else if score.as_f64() > 0.0 {
        Tier::Suspect
    } else {
        Tier::Stable
    }
}

/// The flaky state a row holds after a Report, as its `flaky_since` instant.
///
/// A row with no stored state becomes flaky when its score reaches the Flake
/// threshold; a row that is already flaky keeps the instant it stores until its
/// score falls below the Recover threshold. The gap between the two thresholds is
/// the point: the stored value is what the tiers and the Tier changes are decided
/// from, so it moves at the crossings and nowhere in between. `now` is the instant
/// the caller's clock reports, never a clock this function reads.
///
/// # Examples
///
/// ```
/// use flakeradar_core::{helpers::next_flaky_since, types::Score};
///
/// let score = |value| Score::new(value).expect("a score in 0 to 1");
/// // A first Report at the Flake threshold starts the state at `now`.
/// assert_eq!(next_flaky_since(None, score(0.30), 0.30, 0.20, 7), Some(7));
/// // Between the thresholds the stored instant survives.
/// assert_eq!(
///     next_flaky_since(Some(1), score(0.25), 0.30, 0.20, 7),
///     Some(1)
/// );
/// // Below the Recover threshold it clears.
/// assert_eq!(next_flaky_since(Some(1), score(0.19), 0.30, 0.20, 7), None);
/// ```
#[must_use]
pub fn next_flaky_since<T>(
    flaky_since: Option<T>,
    score: Score,
    flake_threshold: f64,
    recover_threshold: f64,
    now: T,
) -> Option<T> {
    match flaky_since {
        None if score.as_f64() >= flake_threshold => Some(now),
        None => None,
        // A caller that builds `ProcessingSettings` directly can pass a
        // recover threshold above the flake threshold; clamping to the
        // lower of the two keeps a stored state recoverable at all.
        Some(_) if score.as_f64() < recover_threshold.min(flake_threshold) => None,
        Some(stored) => Some(stored),
    }
}

/// Whether a Test is broken: it failed `broken_streak` times in a row.
///
/// A `broken_streak` of zero disables broken detection.
///
/// # Examples
///
/// ```
/// assert!(flakeradar_core::helpers::is_broken(5, 5));
/// assert!(!flakeradar_core::helpers::is_broken(5, 0));
/// ```
#[must_use]
pub fn is_broken(fail_streak: i64, broken_streak: i64) -> bool {
    broken_streak > 0 && fail_streak >= broken_streak
}

/// The trend between a score now and its baseline [`TREND_DAYS`] ago.
///
/// `None` means the baseline is unknown, which is also what a Test or Job with
/// no Score history that old reports.
#[must_use]
pub fn trend_for(current: f64, past: Option<f64>) -> Option<Trend> {
    let past = past?;
    let delta = current - past;
    if delta >= TREND_DELTA {
        Some(Trend::Worsening)
    } else if delta <= -TREND_DELTA {
        Some(Trend::Improving)
    } else {
        Some(Trend::Steady)
    }
}

/// Escapes the LIKE wildcards so user text matches literally.
///
/// Pair it with `ESCAPE '\'`; the backslash is escaped first so it cannot
/// escape the escapes.
///
/// # Examples
///
/// ```
/// assert_eq!(flakeradar_core::helpers::escape_like(r"50%_off\"), r"50\%\_off\\");
/// ```
#[must_use]
pub fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// The issue URL on `web_base` for a Test or Job's issue number, if any.
///
/// `web_base` is the Tracker's web address without a trailing slash, so a
/// self-hosted Tracker stores and accepts URLs on its own address.
#[must_use]
pub fn issue_url(web_base: &str, repo: &str, number: Option<i64>) -> Option<String> {
    let number = number?;
    Some(tracker_issue_url(
        TrackerKind::GitHub,
        web_base,
        repo,
        &number.to_string(),
    ))
}

/// The issue URL one Tracker kind builds for a Destination and issue id.
///
/// GitLab puts `/-/` before `issues`; Forgejo and plugins use the GitHub shape.
#[must_use]
pub fn tracker_issue_url(
    kind: TrackerKind,
    web_base: &str,
    destination: &str,
    issue_id: &str,
) -> String {
    let base = web_base.trim_end_matches('/');
    let destination = destination.trim_matches('/');
    let id = issue_id.trim_start_matches('#');
    match kind {
        TrackerKind::GitLab => format!("{base}/{destination}/-/issues/{id}"),
        TrackerKind::GitHub | TrackerKind::Forgejo | TrackerKind::Plugin => {
            format!("{base}/{destination}/issues/{id}")
        }
    }
}

/// The display key one Tracker kind stores for an issue id.
#[must_use]
pub fn issue_display_key(kind: TrackerKind, issue_id: &str) -> String {
    let id = issue_id.trim_start_matches('#');
    match kind {
        TrackerKind::GitLab | TrackerKind::Forgejo => format!("#{id}"),
        TrackerKind::GitHub | TrackerKind::Plugin => id.to_owned(),
    }
}

/// A reported file path made relative to the Repo root.
///
/// # Examples
///
/// ```
/// assert_eq!(flakeradar_core::helpers::repo_path("frontend", "src/a.ts"), "frontend/src/a.ts");
/// assert_eq!(flakeradar_core::helpers::repo_path("", "src/a.ts"), "src/a.ts");
/// ```
#[must_use]
pub fn repo_path(root: &str, file: &str) -> String {
    if root.is_empty() {
        file.to_owned()
    } else {
        format!("{root}/{file}")
    }
}

/// A Test's Location and the commit to link it at.
///
/// Every field is named because a permalink joins a Repo, a commit and a path:
/// four bare strings in a row would let a caller pass the root where the file
/// belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocationRef<'a> {
    /// The Repo's `owner/name` or `group/subgroup/name`.
    pub repo: &'a str,
    /// The commit SHA the path is read at.
    pub commit_sha: &'a str,
    /// The Project root the file is relative to.
    pub project_root: &'a str,
    /// The file, relative to the Project root.
    pub file: &'a str,
    /// The line, when the report gave one.
    pub line: Option<i64>,
}

/// A source link to a Test's Location on one Forge, when one can be built.
///
/// The base must be an absolute http or https URL without user info, a query or
/// a fragment. The Repo is normalized, and GitHub and Forgejo accept only two
/// parts. A commit SHA is one path segment and is never `.` or `..`. File path
/// segments are percent-safe, drop empty and `.` segments, and refuse `..`. The
/// line anchor is added for a 1-based line only. Answers `None` for any other
/// base, Repo, SHA or path.
#[must_use]
pub fn source_link(kind: ForgeKind, base: &str, location: &LocationRef<'_>) -> Option<String> {
    let mut url = url::Url::parse(base).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let repo = normalize_repo(location.repo).ok()?;
    if matches!(kind, ForgeKind::GitHub | ForgeKind::Forgejo) && repo.split('/').count() != 2 {
        return None;
    }
    let commit_sha = location.commit_sha;
    if commit_sha.is_empty() || commit_sha.contains('/') || commit_sha == "." || commit_sha == ".."
    {
        return None;
    }
    let raw_path = repo_path(location.project_root, location.file);
    let mut path_parts = Vec::new();
    for part in raw_path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part => path_parts.push(part),
        }
    }
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments.pop_if_empty();
        for part in repo.split('/') {
            segments.push(part);
        }
        match kind {
            ForgeKind::GitHub => {
                segments.push("blob");
            }
            ForgeKind::GitLab => {
                segments.push("-");
                segments.push("blob");
            }
            ForgeKind::Forgejo => {
                segments.push("src");
                segments.push("commit");
            }
        }
        segments.push(commit_sha);
        for part in path_parts {
            segments.push(part);
        }
    }
    if let Some(line) = location.line
        && line >= 1
    {
        url.set_fragment(Some(&format!("L{line}")));
    }
    Some(url.into())
}

/// The SHA-256 digest of a Report body, as lowercase hex.
///
/// A Report's duplicate identity includes this digest, so the digest and the
/// stored row cannot disagree.
#[must_use]
pub fn body_digest(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(kani)]
mod proofs;
