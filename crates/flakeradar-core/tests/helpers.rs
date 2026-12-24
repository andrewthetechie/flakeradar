//! What this module promises, asserted from outside it.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a helper or a score is wrong"
)]

use flakeradar_core::model::{Tier, Trend};
use flakeradar_core::tracker::ForgeKind;
use flakeradar_core::types::Score;
use flakeradar_core::{
    helpers::LocationRef, helpers::body_digest, helpers::escape_like, helpers::is_broken,
    helpers::issue_url, helpers::next_flaky_since, helpers::repo_path, helpers::source_link,
    helpers::tier_for, helpers::trend_for,
};

/// The score a test states as a literal.
fn score(value: f64) -> Score {
    Score::new(value).expect("the test states a score")
}

#[test]
fn tier_thresholds_are_inclusive_at_the_top() {
    assert_eq!(tier_for(score(0.25), true), Tier::Flaky);
    assert_eq!(tier_for(score(0.30), false), Tier::Suspect);
    assert_eq!(tier_for(Score::ZERO, false), Tier::Stable);
}

#[test]
fn flaky_state_crosses_at_either_threshold_and_never_above_flake() {
    // `T = i32` stands for the stored instant; only the crossings are under test.
    assert_eq!(next_flaky_since(None, score(0.30), 0.30, 0.20, 7), Some(7));
    assert_eq!(next_flaky_since(None, score(0.29), 0.30, 0.20, 7), None);
    assert_eq!(
        next_flaky_since(Some(1), score(0.25), 0.30, 0.20, 7),
        Some(1)
    );
    assert_eq!(
        next_flaky_since(Some(1), score(0.20), 0.30, 0.20, 7),
        Some(1)
    );
    assert_eq!(next_flaky_since(Some(1), score(0.19), 0.30, 0.20, 7), None);
    // A recover threshold above the flake threshold — which a caller that builds
    // its settings directly can state — still lets the state clear at the lower
    // of the two, and holds above it.
    assert_eq!(
        next_flaky_since(Some(1), score(0.10), 0.05, 0.20, 7),
        Some(1)
    );
    assert_eq!(next_flaky_since(Some(1), score(0.04), 0.05, 0.20, 7), None);
}

#[test]
fn broken_needs_a_threshold_and_enough_failures() {
    assert!(is_broken(5, 5));
    assert!(!is_broken(4, 5));
    assert!(!is_broken(0, 5));
    assert!(!is_broken(99, 0));
}

#[test]
fn trend_compares_against_the_delta() {
    assert_eq!(trend_for(0.55, Some(0.45)), Some(Trend::Worsening));
    assert_eq!(trend_for(0.35, Some(0.45)), Some(Trend::Improving));
    assert_eq!(trend_for(0.47, Some(0.45)), Some(Trend::Steady));
    assert_eq!(trend_for(0.5, None), None);
}

#[test]
fn escape_like_escapes_the_escape_first() {
    assert_eq!(escape_like(r"50%_off\"), r"50\%\_off\\");
    assert_eq!(escape_like("plain"), "plain");
}

#[test]
fn issue_url_needs_a_number() {
    assert_eq!(
        issue_url("https://github.com", "acme/app", Some(7)).as_deref(),
        Some("https://github.com/acme/app/issues/7")
    );
    assert_eq!(
        issue_url("https://git.example/api/v3", "acme/app", Some(7)).as_deref(),
        Some("https://git.example/api/v3/acme/app/issues/7")
    );
    assert_eq!(issue_url("https://github.com", "acme/app", None), None);
}

#[test]
fn repo_path_joins_only_a_non_empty_root() {
    assert_eq!(repo_path("frontend", "src/a.ts"), "frontend/src/a.ts");
    assert_eq!(repo_path("", "src/a.ts"), "src/a.ts");
}

#[test]
fn source_link_anchors_only_a_positive_line_and_keeps_github_links() {
    let at = |project_root: &'static str, line: Option<i64>| {
        source_link(
            ForgeKind::GitHub,
            "https://github.com",
            &LocationRef {
                repo: "acme/app",
                commit_sha: "abc",
                project_root,
                file: "src/a.ts",
                line,
            },
        )
    };
    assert_eq!(
        at("frontend", Some(12)).as_deref(),
        Some("https://github.com/acme/app/blob/abc/frontend/src/a.ts#L12")
    );
    assert_eq!(
        at("", Some(0)).as_deref(),
        Some("https://github.com/acme/app/blob/abc/src/a.ts")
    );
    assert_eq!(
        at("", None).as_deref(),
        Some("https://github.com/acme/app/blob/abc/src/a.ts")
    );
}

#[test]
fn source_link_uses_each_forge_path_and_a_nested_gitlab_repo() {
    let nested = LocationRef {
        repo: "group/sub/app",
        commit_sha: "abc",
        project_root: "",
        file: "p#q.rs",
        line: Some(3),
    };
    assert_eq!(
        source_link(ForgeKind::GitLab, "https://gitlab.com", &nested).as_deref(),
        Some("https://gitlab.com/group/sub/app/-/blob/abc/p%23q.rs#L3")
    );
    let forgejo = LocationRef {
        repo: "owner/repo",
        commit_sha: "abc",
        project_root: "",
        file: "p#q.rs",
        line: Some(3),
    };
    assert_eq!(
        source_link(ForgeKind::Forgejo, "https://codeberg.org", &forgejo).as_deref(),
        Some("https://codeberg.org/owner/repo/src/commit/abc/p%23q.rs#L3")
    );
    let github = LocationRef {
        repo: "owner/repo",
        ..forgejo
    };
    assert_eq!(
        source_link(ForgeKind::GitHub, "https://github.com", &github).as_deref(),
        Some("https://github.com/owner/repo/blob/abc/p%23q.rs#L3")
    );
    assert_eq!(
        source_link(ForgeKind::GitHub, "https://github.com", &nested),
        None,
        "GitHub has no nested Repos"
    );
    assert_eq!(
        source_link(ForgeKind::Forgejo, "https://codeberg.org", &nested),
        None,
        "Forgejo has no nested Repos"
    );
    assert_eq!(
        source_link(ForgeKind::GitLab, "https://gitlab.example/gitlab", &nested).as_deref(),
        Some("https://gitlab.example/gitlab/group/sub/app/-/blob/abc/p%23q.rs#L3"),
        "a Forge under a subpath keeps its path"
    );
}

#[test]
fn source_link_encodes_every_path_part_and_refuses_dot_parts() {
    let at = |file: &'static str, project_root: &'static str, sha: &'static str| {
        source_link(
            ForgeKind::GitHub,
            "https://github.com",
            &LocationRef {
                repo: "acme/app",
                commit_sha: sha,
                project_root,
                file,
                line: Some(7),
            },
        )
    };
    assert_eq!(
        at("a#b?c%d e.rs", "", "abc").as_deref(),
        Some("https://github.com/acme/app/blob/abc/a%23b%3Fc%25d%20e.rs#L7")
    );
    assert_eq!(
        at("a%23b.rs", "", "abc").as_deref(),
        Some("https://github.com/acme/app/blob/abc/a%2523b.rs#L7")
    );
    assert_eq!(
        at("50%_off.rs", "", "abc").as_deref(),
        Some("https://github.com/acme/app/blob/abc/50%25_off.rs#L7")
    );
    assert_eq!(
        at("a/./b", "", "abc").as_deref(),
        Some("https://github.com/acme/app/blob/abc/a/b#L7")
    );
    assert_eq!(
        at("//b", "", "abc").as_deref(),
        Some("https://github.com/acme/app/blob/abc/b#L7")
    );
    assert_eq!(at("a/../b", "", "abc"), None);
    assert_eq!(at("src/a.ts", "", ".."), None);
    assert_eq!(at("src/a.ts", "", "a/b"), None);
    assert_eq!(
        at("src/a.ts", "", "x#y").as_deref(),
        Some("https://github.com/acme/app/blob/x%23y/src/a.ts#L7"),
        "a hash in the SHA is encoded, not a fragment"
    );
}

#[test]
fn source_link_refuses_a_base_that_is_not_a_plain_web_address() {
    let location = LocationRef {
        repo: "acme/app",
        commit_sha: "abc",
        project_root: "",
        file: "src/a.ts",
        line: None,
    };
    for base in [
        "gitlab.example",
        "javascript:alert(1)",
        "https://u:p@h",
        "https://h/?q",
        "https://h/#f",
    ] {
        assert_eq!(
            source_link(ForgeKind::GitLab, base, &location),
            None,
            "{base:?} must be refused"
        );
    }
}

#[test]
fn source_link_refuses_password_only_userinfo_and_bad_commit_shas() {
    let location = |commit_sha: &'static str| LocationRef {
        repo: "acme/app",
        commit_sha,
        project_root: "",
        file: "src/a.ts",
        line: None,
    };
    assert_eq!(
        source_link(
            ForgeKind::GitLab,
            "https://:pass@gitlab.example",
            &location("abc")
        ),
        None,
        "a password without a username is userinfo"
    );
    for commit_sha in ["", ".", "..", "a/b"] {
        assert_eq!(
            source_link(
                ForgeKind::GitHub,
                "https://github.com",
                &location(commit_sha)
            ),
            None,
            "commit SHA {commit_sha:?} must be refused"
        );
    }
    assert!(
        source_link(ForgeKind::GitHub, "https://github.com", &location("abc")).is_some(),
        "a plain commit SHA still builds a link"
    );
}

#[test]
fn body_digest_is_sha256_hex() {
    assert_eq!(
        body_digest(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn tracker_issue_urls_and_display_keys_follow_the_kind() {
    use flakeradar_core::helpers::{issue_display_key, tracker_issue_url};
    use flakeradar_core::tracker::TrackerKind;

    assert_eq!(
        tracker_issue_url(
            TrackerKind::GitHub,
            "https://gitlab.com/",
            "group/sub/app",
            "#12"
        ),
        "https://gitlab.com/group/sub/app/issues/12"
    );
    assert_eq!(
        tracker_issue_url(
            TrackerKind::GitLab,
            "https://gitlab.com",
            "group/sub/app",
            "12"
        ),
        "https://gitlab.com/group/sub/app/-/issues/12"
    );
    assert_eq!(issue_display_key(TrackerKind::GitHub, "12"), "12");
    assert_eq!(issue_display_key(TrackerKind::GitLab, "12"), "#12");
    assert_eq!(issue_display_key(TrackerKind::Forgejo, "#7"), "#7");
    assert_eq!(issue_display_key(TrackerKind::Plugin, "QA-1"), "QA-1");
}
