//! The Tracker, Forge and Issue-state vocabulary on the wire.
//!
//! Every enum's spelling is the same one the schema stores and the JSON serves,
//! so a stored value round-trips and an unknown one is refused rather than
//! guessed.

// Rust guideline compliant 2026-07-21

use flakeradar_core::tracker::{ForgeKind, ForgeSource, IssueState, TrackerKind};

#[test]
fn every_tracker_kind_round_trips_its_wire_spelling_and_forge_flag() {
    let kinds = [
        (TrackerKind::GitHub, "github", true),
        (TrackerKind::GitLab, "gitlab", true),
        (TrackerKind::Forgejo, "forgejo", true),
        (TrackerKind::Plugin, "plugin", false),
    ];
    for (kind, spelling, is_forge) in kinds {
        assert_eq!(kind.as_str(), spelling);
        assert_eq!(kind.to_string(), spelling);
        assert_eq!(TrackerKind::from_wire(spelling), Some(kind));
        assert_eq!(kind.is_forge(), is_forge);
    }
    for unknown in ["", "Github", "jira", "github "] {
        assert_eq!(TrackerKind::from_wire(unknown), None, "{unknown:?}");
    }
}

#[test]
fn every_forge_kind_round_trips_its_wire_spelling() {
    let kinds = [
        (ForgeKind::GitHub, "github"),
        (ForgeKind::GitLab, "gitlab"),
        (ForgeKind::Forgejo, "forgejo"),
    ];
    for (kind, spelling) in kinds {
        assert_eq!(kind.as_str(), spelling);
        assert_eq!(kind.to_string(), spelling);
        assert_eq!(ForgeKind::from_wire(spelling), Some(kind));
    }
    for unknown in ["", "GitHub", "bitbucket", "plugin"] {
        assert_eq!(ForgeKind::from_wire(unknown), None, "{unknown:?}");
    }
}

#[test]
fn every_forge_source_round_trips_its_wire_spelling() {
    let sources = [
        (ForgeSource::Manual, "manual"),
        (ForgeSource::Tracker, "tracker"),
        (ForgeSource::Upload, "upload"),
        (ForgeSource::Pipeline, "pipeline"),
    ];
    for (source, spelling) in sources {
        assert_eq!(source.as_str(), spelling);
        assert_eq!(source.to_string(), spelling);
        assert_eq!(ForgeSource::from_wire(spelling), Some(source));
        assert_eq!(
            serde_json::to_value(source).ok(),
            Some(serde_json::json!(spelling))
        );
    }
    for unknown in ["", "Manual", "repo", "manual "] {
        assert_eq!(ForgeSource::from_wire(unknown), None, "{unknown:?}");
    }
}

#[test]
fn every_active_issue_state_round_trips_and_closed_is_no_active_state() {
    let states = [
        (IssueState::Open, "open"),
        (IssueState::Declined, "declined"),
        (IssueState::Moved, "moved"),
    ];
    for (state, spelling) in states {
        assert_eq!(state.as_str(), spelling);
        assert_eq!(state.to_string(), spelling);
        assert_eq!(IssueState::from_wire(spelling), Some(state));
    }
    for unknown in ["", "Open", "closed", "open "] {
        assert_eq!(IssueState::from_wire(unknown), None, "{unknown:?}");
    }
}
