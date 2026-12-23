//! Federated sign-in vocabulary: how a User logs in, the provider groups and a
//! verified provider identity.

// Rust guideline compliant 2026-07-21

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// How a User signs in to FlakeRadar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(rename_all = "lowercase")]
pub enum LoginMethod {
    /// A username and FlakeRadar password.
    Local,
    /// The configured identity provider only.
    Federated,
}

impl LoginMethod {
    /// The spelling the database and JSON wire use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Federated => "federated",
        }
    }

    /// Parses a stored or wire spelling.
    #[must_use]
    pub fn from_wire(text: &str) -> Option<Self> {
        match text {
            "local" => Some(Self::Local),
            "federated" => Some(Self::Federated),
            _ => None,
        }
    }
}

impl fmt::Display for LoginMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The groups a provider sent at a User's last login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Groups {
    /// The provider sent a complete list, which may be empty.
    Known(Vec<String>),
    /// The provider omitted the list or cut it off.
    Unknown,
}

impl Groups {
    /// The JSON value to store, where `None` means unknown.
    #[must_use]
    pub fn as_stored(&self) -> Option<Vec<String>> {
        match self {
            Self::Known(groups) => Some(groups.clone()),
            Self::Unknown => None,
        }
    }

    /// Reads the stored JSON value, where `None` means unknown.
    #[must_use]
    pub fn from_stored(stored: Option<Vec<String>>) -> Self {
        stored.map_or(Self::Unknown, Self::Known)
    }
}

/// An identity the provider verified for one login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    /// The provider's issuer, exactly as configured and verified.
    pub issuer: String,
    /// The provider's subject for the person.
    pub subject: String,
    /// The username claim, when the provider sent one.
    pub username: Option<String>,
    /// The provider's groups, known or unknown.
    pub groups: Groups,
}
