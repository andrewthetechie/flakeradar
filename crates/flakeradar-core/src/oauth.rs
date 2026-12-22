//! The JSON shapes of MCP sign-in that the web UI reads and sends.

// Rust guideline compliant 2026-07-21

use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;

/// The client the approval page asks about.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthorizeClientOut {
    /// The name the client gave itself.
    pub name: String,
    /// Its `client_id`.
    pub id: String,
    /// Its home page, when it named one.
    pub uri: Option<String>,
    /// Where the browser goes after the decision.
    pub redirect_host: String,
    /// Whether the name comes from a metadata document at the `client_id` URL.
    pub verified_by_metadata: bool,
}

/// How much a client asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum McpAccess {
    /// The reading tools.
    Read,
    /// Also linking and unlinking issues.
    Write,
}

/// `GET /api/oauth/authorize`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuthorizeOut {
    /// What the decision names; single use, good for this session for 10 minutes.
    pub request_id: String,
    /// The client.
    pub client: AuthorizeClientOut,
    /// What it asks for.
    pub requested: McpAccess,
    /// Whether this User can grant writing at all.
    pub can_write: bool,
}

/// `POST /api/oauth/authorize`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DecisionOut {
    /// The client's redirect URI with the answer on it.
    pub redirect_to: String,
}

/// One connected MCP client.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct McpClientOut {
    /// The grant's id.
    pub id: i64,
    /// The client's name.
    pub client_name: String,
    /// Whether it may only read.
    pub read_only: bool,
    /// When it was approved.
    pub created_at: DateTime<Utc>,
    /// When it last called, to the minute.
    pub last_used_at: Option<DateTime<Utc>>,
}

/// `GET /api/account/mcp-clients`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct McpClientListOut {
    /// Newest first.
    pub items: Vec<McpClientOut>,
}
