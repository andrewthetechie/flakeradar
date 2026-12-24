//! The Tracker and Repo-assignment request and answer shapes.

// Rust guideline compliant 2026-07-21

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

use crate::dto::optional_timestamp;
use crate::tracker::{ForgeKind, ForgeSource, TrackerKind};

fn default_issue_label() -> String {
    "flakeradar".to_owned()
}

fn default_declined_label() -> String {
    "wontfix".to_owned()
}

const fn default_enabled() -> bool {
    true
}

/// Whether a Tracker's stored credential can be read with the server's keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TrackerCredentialState {
    /// No credential is stored.
    None,
    /// A credential is stored and opens with a configured key.
    Ready,
    /// A credential is stored and cannot be opened with the configured keys.
    Unreadable,
}

/// One Tracker as the admin API serves it, without its credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackerOut {
    /// The Tracker's id.
    pub id: i32,
    /// The Tracker's display and audit name.
    pub name: String,
    /// The Tracker's kind.
    pub kind: TrackerKind,
    /// The configured server address.
    pub address: String,
    /// The label FlakeRadar applies to filed issues.
    pub issue_label: String,
    /// The label that means a declined issue on kinds without a close reason.
    pub declined_label: String,
    /// The Destination used when a Repo names none.
    pub default_destination: Option<String>,
    /// Whether the Tracker files and checks.
    pub enabled: bool,
    /// Whether this is the default Tracker.
    pub is_default: bool,
    /// Whether a sealed credential is stored.
    pub has_credential: bool,
    /// How many live Issue links the Tracker holds.
    pub link_count: i64,
    /// How many Repos name this Tracker.
    pub assigned_repos: i64,
    /// Whether the stored credential is absent, ready or unreadable.
    pub credential_state: TrackerCredentialState,
    /// When the Tracker last had an accepted call.
    #[serde(with = "optional_timestamp")]
    pub last_success_at: Option<DateTime<Utc>>,
    /// When the Tracker last failed.
    #[serde(with = "optional_timestamp")]
    pub last_error_at: Option<DateTime<Utc>>,
    /// The last failure text, never a credential.
    pub last_error: Option<String>,
}

/// Every Tracker the admin API lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackerListOut {
    /// The Trackers in id order.
    pub items: Vec<TrackerOut>,
    /// How many Trackers exist.
    pub total: i64,
}

/// The answer to a Tracker connection test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackerTestOut {
    /// Whether the Tracker accepted the test.
    pub ok: bool,
    /// A short sentence safe to show an admin.
    pub detail: String,
}

/// The create Tracker request body.
#[derive(Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackerCreateIn {
    /// The Tracker's name.
    pub name: String,
    /// The Tracker's kind.
    pub kind: TrackerKind,
    /// The Tracker's address.
    pub address: String,
    /// The issue label.
    #[serde(default = "default_issue_label")]
    pub issue_label: String,
    /// The declined label.
    #[serde(default = "default_declined_label")]
    pub declined_label: String,
    /// The default Destination.
    #[serde(default)]
    pub default_destination: Option<String>,
    /// Whether the Tracker is enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Whether the Tracker is the default.
    #[serde(default)]
    pub is_default: bool,
    /// An optional plaintext credential to seal and store.
    #[serde(default)]
    pub credential: Option<String>,
}

impl std::fmt::Debug for TrackerCreateIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackerCreateIn")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("address", &self.address)
            .field("issue_label", &self.issue_label)
            .field("declined_label", &self.declined_label)
            .field("default_destination", &self.default_destination)
            .field("enabled", &self.enabled)
            .field("is_default", &self.is_default)
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Reads an optional string where `null` clears it and an absent field keeps it.
#[expect(
    clippy::option_option,
    reason = "None keeps the field unchanged while Some(None) clears it"
)]
fn nullable_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

/// Reads an optional Forge kind where `null` clears it and an absent field keeps it.
#[expect(
    clippy::option_option,
    reason = "None keeps the field unchanged while Some(None) clears it"
)]
fn nullable_forge_kind<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<ForgeKind>>, D::Error> {
    Option::<ForgeKind>::deserialize(deserializer).map(Some)
}

/// The PATCH Tracker request body.
///
/// Changing the address or the kind removes the credential. Enter it again.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackerPatchIn {
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// A new kind.
    #[serde(default)]
    pub kind: Option<TrackerKind>,
    /// A new address. Changing the address or the kind removes the credential. Enter it again.
    #[serde(default)]
    pub address: Option<String>,
    /// A new issue label.
    #[serde(default)]
    pub issue_label: Option<String>,
    /// A new declined label.
    #[serde(default)]
    pub declined_label: Option<String>,
    /// A new default Destination; `null` clears it, absent keeps it.
    #[serde(default, deserialize_with = "nullable_string")]
    pub default_destination: Option<Option<String>>,
    /// A new enabled flag.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// A new default flag.
    #[serde(default)]
    pub is_default: Option<bool>,
}

/// The replace-credential request body.
#[derive(Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackerCredentialIn {
    /// The plaintext token to seal.
    pub credential: String,
}

impl std::fmt::Debug for TrackerCredentialIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackerCredentialIn")
            .field("credential", &"<redacted>")
            .finish()
    }
}

/// One Repo's Tracker and Destination assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoAssignmentOut {
    /// The Repo's `owner/name` or `group/subgroup/name`.
    pub repo: String,
    /// Whether the Repo uses the default Tracker.
    pub use_default_tracker: bool,
    /// The named Tracker, when the Repo names one.
    pub tracker_id: Option<i32>,
    /// The named Tracker's name, when the Repo names one.
    pub tracker_name: Option<String>,
    /// The effective Tracker, when one resolves.
    pub effective_tracker_id: Option<i32>,
    /// The effective Tracker's name, when one resolves.
    pub effective_tracker_name: Option<String>,
    /// The effective Tracker's kind, when one resolves.
    pub effective_tracker_kind: Option<TrackerKind>,
    /// The Repo's own Destination override.
    pub destination: Option<String>,
    /// The Destination the Repo resolves to.
    pub effective_destination: Option<String>,
    /// The Repo's Forge kind, when one is set.
    pub forge_kind: Option<ForgeKind>,
    /// The Repo's Forge address, when one is set.
    pub forge_address: Option<String>,
    /// The Forge kind the newest JUnit upload of the Repo named, when one did.
    pub upload_forge_kind: Option<ForgeKind>,
    /// The Forge web address the newest JUnit upload of the Repo named, when one did.
    pub upload_forge_address: Option<String>,
    /// Where the effective source Forge came from, when one resolves.
    pub effective_forge_source: Option<ForgeSource>,
    /// The Forge kind source links use, when one resolves.
    pub effective_forge_kind: Option<ForgeKind>,
    /// The Forge web base source links use, when one resolves.
    pub effective_forge_address: Option<String>,
}

/// Every Repo assignment, ordered by Repo name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoAssignmentListOut {
    /// Every Repo's assignment.
    pub items: Vec<RepoAssignmentOut>,
    /// How many Repos exist.
    pub total: i64,
}

/// The Repo assignment request body.
///
/// Every PUT replaces `use_default_tracker`, `tracker_id` and `destination`;
/// send the current choice as well. The Forge pair is kept when both fields
/// are absent and cleared when both are `null`. `clear_upload_forge` clears
/// the upload Forge pair; the next JUnit upload that names a Forge sets it
/// again.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RepoAssignmentIn {
    /// Whether the Repo uses the default Tracker.
    #[serde(default)]
    pub use_default_tracker: bool,
    /// The named Tracker, when the Repo names one.
    #[serde(default)]
    pub tracker_id: Option<i32>,
    /// The Repo's own Destination override.
    #[serde(default)]
    pub destination: Option<String>,
    /// The manual Forge kind; `null` clears it, absent keeps it. Must be set or cleared with `forge_address`.
    #[serde(default, deserialize_with = "nullable_forge_kind")]
    pub forge_kind: Option<Option<ForgeKind>>,
    /// The manual Forge web address; `null` clears it, absent keeps it. Must be set or cleared with `forge_kind`.
    #[serde(default, deserialize_with = "nullable_string")]
    pub forge_address: Option<Option<String>>,
    /// Clear the upload Forge pair; the next JUnit upload that names a Forge sets it again.
    #[serde(default)]
    pub clear_upload_forge: bool,
}
