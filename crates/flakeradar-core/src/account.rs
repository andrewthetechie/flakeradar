//! The answers of the sign-in and account routes.

// Rust guideline compliant 2026-07-21

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::auth::{AccessLevel, UserOut};
use crate::federated::LoginMethod;

/// The signed-in User.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MeOut {
    /// The User's id.
    pub id: i64,
    /// The username.
    pub username: String,
    /// What the User may do.
    pub access_level: AccessLevel,
    /// Whether the Scope covers every Repo.
    pub all_repos: bool,
    /// The Repos of a limited Scope.
    pub repos: Vec<String>,
    /// Whether the User must choose a new password before anything else.
    pub must_change_password: bool,
    /// Whether signing in needs a second step.
    pub totp_enabled: bool,
    /// How the User signs in.
    pub login_method: LoginMethod,
}

impl From<UserOut> for MeOut {
    fn from(user: UserOut) -> Self {
        Self {
            id: user.id,
            username: user.username,
            access_level: user.access_level,
            all_repos: user.all_repos,
            repos: user.repos,
            must_change_password: user.must_change_password,
            totp_enabled: user.totp_enabled,
            login_method: user.login_method,
        }
    }
}

/// A problem an admin should see.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthWarningOut {
    /// The problem, such as `totp_key_unreadable` or `tracker_failing`.
    pub code: String,
    /// How many Users it affects, for a 2FA key warning.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affected: Option<u64>,
    /// Failing Trackers named by a `tracker_failing` warning.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trackers: Vec<String>,
}

/// The provider login button, when an identity provider is configured.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProviderLoginOut {
    /// The label of the provider login button.
    pub button_label: String,
}

/// What the web UI asks first.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the auth state answer mirrors the wire contract field by field"
)]
pub struct AuthStateOut {
    /// No User exists yet.
    pub setup_required: bool,
    /// The signed-in User, or null.
    pub user: Option<MeOut>,
    /// Whether 2FA can be turned on.
    pub totp_available: bool,
    /// Whether this instance can ask for a captcha.
    pub captcha_available: bool,
    /// The provider login button, or null when provider login is off.
    pub provider: Option<ProviderLoginOut>,
    /// Whether the dashboard sends its telemetry records for this User.
    pub telemetry: bool,
    /// Problems, sent to admins only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<AuthWarningOut>>,
}

/// The body of `POST /api/auth/link`.
#[derive(Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkPreviewBody {
    /// The single-use link secret.
    pub token: String,
}

impl fmt::Debug for LinkPreviewBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkPreviewBody")
            .field("token", &"<redacted>")
            .finish()
    }
}

/// The User a live link names.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LinkPreviewOut {
    /// The User's username.
    pub username: String,
}

/// The body of `POST /api/auth/oidc/start`.
#[derive(Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OidcStartBody {
    /// The same-install page to return to after login.
    #[serde(default)]
    pub next: Option<String>,
    /// The single-use link secret, when signing in through a link.
    #[serde(default)]
    pub link: Option<String>,
}

impl fmt::Debug for OidcStartBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcStartBody")
            .field("next", &self.next)
            .field("link", &self.link.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Where the browser goes to start the provider login.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OidcStartOut {
    /// The provider authorization URL.
    pub authorize_url: String,
}

/// A single-use link an admin created for a User.
///
/// The URL holds the link secret, so `Debug` redacts it.
#[derive(Clone, Serialize, ToSchema)]
pub struct UserLinkOut {
    /// The login URL that carries the link secret.
    pub url: String,
    /// When the link expires.
    pub expires_at: DateTime<Utc>,
}

impl fmt::Debug for UserLinkOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserLinkOut")
            .field("url", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// What a sign-in step answers.
#[derive(Clone, Serialize, ToSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LoginOut {
    /// Signed in; the response sets the session cookie.
    Ok {
        /// The signed-in User.
        user: MeOut,
    },
    /// The password was right and a code is needed.
    TotpRequired {
        /// The single-use ticket for the second step.
        ticket: String,
    },
}

impl fmt::Debug for LoginOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ok { user } => f.debug_struct("Ok").field("user", user).finish(),
            Self::TotpRequired { .. } => f.write_str("TotpRequired(..)"),
        }
    }
}

/// Why a sign-in step was refused.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LoginRefusedOut {
    /// The message.
    pub detail: String,
    /// Whether the next password attempt needs a captcha.
    pub captcha_required: bool,
}

/// What an authenticator app needs.
#[derive(Clone, Serialize, ToSchema)]
pub struct TotpStartOut {
    /// The secret in base32.
    pub secret: String,
    /// The `otpauth://` URI.
    pub otpauth_uri: String,
    /// The URI as an SVG QR code.
    pub qr_svg: String,
}

impl fmt::Debug for TotpStartOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TotpStartOut(..)")
    }
}

/// The recovery codes, shown once.
#[derive(Clone, Serialize, ToSchema)]
pub struct RecoveryCodesOut {
    /// Ten codes, each valid once.
    pub recovery_codes: Vec<String>,
}

impl fmt::Debug for RecoveryCodesOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryCodesOut(..)")
    }
}

/// One of the User's live sessions.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SessionOut {
    /// The session's id.
    pub id: i64,
    /// When it began.
    pub created_at: DateTime<Utc>,
    /// When it last made a request.
    pub last_seen_at: DateTime<Utc>,
    /// The address it began from.
    pub ip: Option<String>,
    /// The browser it began with.
    pub user_agent: Option<String>,
    /// Whether it is the session asking.
    pub current: bool,
}

/// The User's live sessions.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SessionListOut {
    /// Newest activity first.
    pub items: Vec<SessionOut>,
}

/// One Group mapping rule in a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupMappingRuleIn {
    /// The provider group name, matched exactly.
    pub group: String,
    /// The Access level the rule grants.
    pub access_level: AccessLevel,
    /// Whether the rule covers every Repo.
    #[serde(default)]
    pub all_repos: bool,
    /// The Repo names of a limited Scope.
    #[serde(default)]
    pub repos: Vec<String>,
}

/// One Group mapping rule as returned by the admin API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GroupMappingRuleOut {
    /// The provider group name.
    pub group: String,
    /// The Access level the rule grants.
    pub access_level: AccessLevel,
    /// Whether the rule covers every Repo.
    pub all_repos: bool,
    /// The Repo names of a limited Scope.
    pub repos: Vec<String>,
}

/// The Group mapping rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GroupMappingListOut {
    /// Every rule, ordered by group name.
    pub rules: Vec<GroupMappingRuleOut>,
}

/// The body of a preview request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupMappingPreviewIn {
    /// The rules to evaluate the preview for.
    pub rules: Vec<GroupMappingRuleIn>,
}

/// The body of a save request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupMappingUpdateIn {
    /// The rules to save.
    pub rules: Vec<GroupMappingRuleIn>,
    /// The preview the admin confirmed.
    pub expected: GroupMappingPreviewOut,
    /// The rule list the page started from.
    pub expected_before: Vec<GroupMappingRuleOut>,
}

/// What saving the Group mapping would do to Users and admins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GroupMappingPreviewOut {
    /// Users who gain access or a broader Scope.
    pub gain: u64,
    /// Users who lose access completely.
    pub lose: u64,
    /// Users who get less or different access.
    pub change: u64,
    /// Federated Users whose groups are unknown or not stored yet.
    pub unknown_groups: u64,
    /// Active local admins, who can always sign in.
    pub admins_local: u64,
    /// Admins who can sign in after the save.
    pub admins_after: u64,
    /// Federated admins whose groups are unknown.
    pub admins_unknown_groups: u64,
    /// Whether the acting federated admin loses access by this save.
    pub actor_loses_access: bool,
}

/// The result of saving the Group mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GroupMappingSaveOut {
    /// The saved rules.
    pub rules: Vec<GroupMappingRuleOut>,
    /// Users who gained access.
    pub gain: u64,
    /// Users who lost access completely.
    pub lose: u64,
    /// Users who got less or different access.
    pub change: u64,
    /// Federated Users whose groups are unknown or not stored yet.
    pub unknown_groups: u64,
}
