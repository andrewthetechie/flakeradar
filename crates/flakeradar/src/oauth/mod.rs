//! What the MCP sign-in routes and the MCP transport share: the issuer, the
//! redirect URI rules and the client metadata fetch.

pub mod address;
pub mod limit;
pub mod metadata;
pub mod redirect;

// Rust guideline compliant 2026-07-21

use flakeradar_db::oauth as store;
use reqwest::Url;

use crate::app::AppState;
use crate::login_guard::LoginGuard;
use crate::oauth::limit::RegistrationLimit;
use crate::oauth::metadata::MetadataClient;
use crate::settings::Settings;

/// The scope that lets a client call the reading tools.
pub const SCOPE_READ: &str = "mcp:read";

/// The scope that also lets it link and unlink issues.
pub const SCOPE_WRITE: &str = "mcp:write";

/// What one process keeps for MCP sign-in.
#[derive(Debug, Default)]
pub struct OAuthServices {
    /// Fetches Client ID Metadata Documents.
    pub metadata: MetadataClient,
    /// The per-address limit on `/oauth/register`.
    pub registrations: LoginGuard,
    /// The limit on `/oauth/register` across all addresses.
    pub all_registrations: RegistrationLimit,
}

/// The name of the client `client_id` names, when this server knows it. Nothing
/// is fetched to find out.
pub(crate) async fn known_client_name(state: &AppState, client_id: &str) -> Option<String> {
    if client_id.len() > metadata::CLIENT_ID_MAX || client_id.contains(char::is_control) {
        return None;
    }
    let stored = store::client_name(state.pool(), client_id).await;
    stored.ok().flatten().or_else(|| {
        state
            .oauth()
            .metadata
            .remembered_name(client_id, state.clock().now())
    })
}

/// Records a refused token request or Bearer token, at most once a minute for
/// each address and reason. A failure to record is logged, and the refusal that
/// is being answered stands.
pub(crate) async fn record_refusal(
    state: &AppState,
    action: &str,
    reason: &str,
    client_name: Option<&str>,
    ip: Option<&str>,
) {
    let now = state.clock().now();
    let recorded = store::record_refusal(state.pool(), action, reason, client_name, ip, now).await;
    if let Err(error) = recorded {
        tracing::warn!(
            name: "oauth.audit_refusal.failed",
            action,
            error = %error,
            "a refused request could not be recorded",
        );
    }
}

/// The issuer this instance is, when `FLAKERADAR_PUBLIC_URL` can be one.
///
/// It can when it is an `https` URL, or an `http` URL of the local host, with no
/// path, query or user information. The answer has no trailing slash.
#[must_use]
pub fn issuer(settings: &Settings) -> Option<String> {
    let url = Url::parse(settings.public_url.trim()).ok()?;
    let secure = match url.scheme() {
        "https" => url.host().is_some(),
        "http" => redirect::is_loopback(&url),
        _ => false,
    };
    let bare = url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    (secure && bare).then(|| url.origin().ascii_serialization())
}

/// The URL of the MCP endpoint, which every access token is bound to.
#[must_use]
pub fn resource(issuer: &str) -> String {
    format!("{issuer}/mcp/")
}

/// Whether a `resource` parameter names the MCP endpoint of `issuer`.
///
/// The trailing slash may be left off, and the scheme and host may be written
/// in any case.
#[must_use]
pub fn is_resource(presented: &str, issuer: &str) -> bool {
    let canonical = resource(issuer);
    Url::parse(presented).is_ok_and(|url| {
        url.as_str() == canonical || Some(url.as_str()) == canonical.strip_suffix('/')
    })
}
