//! Tracker, Forge and Issue-link vocabulary shared by the DTOs, database and server.
//!
//! A Tracker is one configured connection to a system that holds issues, and a
//! Forge is one of the three Tracker kinds that hosts source code (ADR 0018).
//! The wire spelling of every enum is the string the schema stores and the JSON
//! answers serve, so a value never changes form between the two.

// Rust guideline compliant 2026-07-21

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The type of system a Tracker connects to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(rename_all = "lowercase")]
pub enum TrackerKind {
    /// GitHub issue automation.
    GitHub,
    /// GitLab issue automation.
    GitLab,
    /// Forgejo issue automation.
    Forgejo,
    /// A custom HTTP plugin.
    Plugin,
}

impl TrackerKind {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Forgejo => "forgejo",
            Self::Plugin => "plugin",
        }
    }

    /// Parses a stored or wire spelling.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "github" => Some(Self::GitHub),
            "gitlab" => Some(Self::GitLab),
            "forgejo" => Some(Self::Forgejo),
            "plugin" => Some(Self::Plugin),
            _ => None,
        }
    }

    /// Whether this kind hosts source code.
    #[must_use]
    pub fn is_forge(self) -> bool {
        !matches!(self, Self::Plugin)
    }
}

impl fmt::Display for TrackerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The kind of Forge a Repo's source links point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(rename_all = "lowercase")]
pub enum ForgeKind {
    /// GitHub.
    GitHub,
    /// GitLab.
    GitLab,
    /// Forgejo.
    Forgejo,
}

impl ForgeKind {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Forgejo => "forgejo",
        }
    }

    /// Parses a stored or wire spelling.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "github" => Some(Self::GitHub),
            "gitlab" => Some(Self::GitLab),
            "forgejo" => Some(Self::Forgejo),
            _ => None,
        }
    }
}

impl fmt::Display for ForgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a Repo's effective source Forge came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(rename_all = "lowercase")]
pub enum ForgeSource {
    /// The manual Source forge set on the Repo.
    Manual,
    /// The Repo's effective Tracker, when its kind is a Forge.
    Tracker,
    /// The Forge named by the newest JUnit upload of the Repo.
    Upload,
    /// `https://github.com` from a Pipeline that uses the `github` provider.
    Pipeline,
}

impl ForgeSource {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Tracker => "tracker",
            Self::Upload => "upload",
            Self::Pipeline => "pipeline",
        }
    }

    /// Parses a stored or wire spelling.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "manual" => Some(Self::Manual),
            "tracker" => Some(Self::Tracker),
            "upload" => Some(Self::Upload),
            "pipeline" => Some(Self::Pipeline),
            _ => None,
        }
    }
}

impl fmt::Display for ForgeSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The state an active Issue link reports; a remembered close is not a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(rename_all = "lowercase")]
pub enum IssueState {
    /// The issue is open.
    Open,
    /// The team closed the issue because it accepts the flake.
    Declined,
    /// The issue moved and its new place cannot be read.
    Moved,
}

impl IssueState {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Declined => "declined",
            Self::Moved => "moved",
        }
    }

    /// Parses an active state spelling; `closed` is not one.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "open" => Some(Self::Open),
            "declined" => Some(Self::Declined),
            "moved" => Some(Self::Moved),
            _ => None,
        }
    }
}

impl fmt::Display for IssueState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The issue object every Test and Job answer carries for its Issue link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IssueOut {
    /// The Tracker's name.
    pub tracker: String,
    /// The Tracker's kind.
    pub tracker_kind: TrackerKind,
    /// The issue's display key within its Tracker.
    pub key: String,
    /// The issue's URL.
    pub url: String,
    /// The link's state: open, declined or moved.
    pub state: IssueState,
}
