//! The answers of the sign-in and account routes.

// Rust guideline compliant 2026-07-21

use std::fmt;

use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;

use crate::auth::{AccessLevel, UserOut};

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

/// What the web UI asks first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthStateOut {
    /// No User exists yet.
    pub setup_required: bool,
    /// The signed-in User, or null.
    pub user: Option<MeOut>,
    /// Whether 2FA can be turned on.
    pub totp_available: bool,
    /// Whether this instance can ask for a captcha.
    pub captcha_available: bool,
    /// Problems, sent to admins only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<AuthWarningOut>>,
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
