//! Issue links from a key or a URL, checked against the Tracker and its Destination.

// Rust guideline compliant 2026-07-21

use chrono::Utc;
use flakeradar_core::auth::{Caller, Scope as AccessScope};
use flakeradar_core::dto::MAX_ISSUE_NUMBER;
use flakeradar_core::helpers::{issue_display_key, tracker_issue_url};
use flakeradar_core::model::EntityKind;
use flakeradar_core::text::strip_wire_whitespace;
use flakeradar_core::tracker::TrackerKind;
use flakeradar_db::issue_links::{
    self, IssueLinkError, LinkContext, LinkError, LinkIssue, LinkedOut,
};
use flakeradar_db::reads::ReadSettings;
use sea_orm::DatabaseConnection;

use crate::settings::Settings;
use crate::trackers::http::Http;
use crate::trackers::policy::Verdict;
use crate::trackers::registry;

/// The key or URL a link request carries.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinkInput<'a> {
    /// A numeric issue key, the legacy spelling.
    pub number: Option<i64>,
    /// The issue's display key, such as `12` or `#12`.
    pub key: Option<&'a str>,
    /// The issue's URL, when the caller sent one.
    pub url: Option<&'a str>,
}

/// Why a link request failed at the service boundary.
#[derive(Debug, thiserror::Error)]
pub enum LinkServiceError {
    /// A link rule or database failure.
    #[error(transparent)]
    Link(#[from] LinkError),
    /// The Tracker could not answer, so the link was not stored.
    #[error("{0}")]
    Unavailable(String),
}

impl From<flakeradar_db::DbError> for LinkServiceError {
    fn from(error: flakeradar_db::DbError) -> Self {
        LinkError::Database(error).into()
    }
}

/// A refusal with one message.
fn refused(detail: impl Into<String>) -> LinkServiceError {
    LinkError::Refused(IssueLinkError::NotLinkable(detail.into())).into()
}

/// Parses a forge issue key such as `12` or `#12`.
fn parse_key_id(key: &str) -> Option<i64> {
    let trimmed = strip_wire_whitespace(key);
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    digits
        .parse::<i64>()
        .ok()
        .filter(|number| (1..=MAX_ISSUE_NUMBER).contains(number))
}

/// The numeric issue id at the end of a forge issue URL path.
fn id_from_url(raw: &str) -> Option<i64> {
    let raw = strip_wire_whitespace(raw);
    let parsed = url::Url::parse(raw).ok()?;
    let last = parsed.path().trim_end_matches('/').rsplit('/').next()?;
    last.parse::<i64>()
        .ok()
        .filter(|number| (1..=MAX_ISSUE_NUMBER).contains(number))
}

/// The destinations an issue link may name for a Repo.
fn allowed_destinations(repo: &str, destination: &str) -> Vec<String> {
    let mut allowed = vec![destination.to_owned()];
    if !destination.eq_ignore_ascii_case(repo) {
        allowed.push(repo.to_owned());
    }
    allowed
}

/// The URL spellings a forge accepts for one issue.
fn accepted_urls(
    kind: TrackerKind,
    web_base: &str,
    destination: &str,
    issue_id: &str,
) -> Vec<String> {
    let mut urls = vec![tracker_issue_url(kind, web_base, destination, issue_id)];
    if kind == TrackerKind::GitLab {
        urls.push(format!(
            "{}/{}/-/work_items/{issue_id}",
            web_base.trim_end_matches('/'),
            destination.trim_matches('/')
        ));
    }
    urls
}

/// The Destination a URL names among those allowed for the Repo.
fn destination_from_url(context: &LinkContext, issue_id: i64, raw_url: &str) -> Option<String> {
    let normalized = strip_wire_whitespace(raw_url)
        .trim_end_matches('/')
        .to_lowercase();
    if normalized.is_empty() {
        return None;
    }
    let issue_id = issue_id.to_string();
    let web_base = context.tracker.web_base();
    allowed_destinations(&context.repo, &context.destination)
        .into_iter()
        .find(|destination| {
            accepted_urls(context.tracker.kind, &web_base, destination, &issue_id)
                .iter()
                .any(|url| url.to_lowercase() == normalized)
        })
}

/// The expected URL named in a refusal.
fn expected_url(context: &LinkContext, issue_id: i64) -> String {
    tracker_issue_url(
        context.tracker.kind,
        &context.tracker.web_base(),
        &context.destination,
        &issue_id.to_string(),
    )
}

/// Builds a forge link without a credential, applying the URL rule.
fn build_without_credential(
    context: &LinkContext,
    target: EntityKind,
    input: LinkInput<'_>,
) -> Result<(String, LinkIssue), LinkServiceError> {
    let url = input
        .url
        .map(strip_wire_whitespace)
        .filter(|url| !url.is_empty());
    let key = input
        .key
        .map(strip_wire_whitespace)
        .filter(|key| !key.is_empty());
    let legacy_number = input.number;
    if key.is_none()
        && url.is_none()
        && let Some(number) = legacy_number
        && !(1..=MAX_ISSUE_NUMBER).contains(&number)
    {
        return Err(refused(format!(
            "number must be between 1 and {MAX_ISSUE_NUMBER}"
        )));
    }
    let key_text = key.map(str::to_owned).or_else(|| {
        legacy_number
            .filter(|number| *number > 0)
            .map(|n| n.to_string())
    });
    let from_key = match key_text.as_deref() {
        Some(text) => match parse_key_id(text) {
            Some(id) => Some(id),
            None => {
                return Err(refused(
                    "the issue key must name an issue number on this Tracker",
                ));
            }
        },
        None => None,
    };
    let from_url = url.and_then(id_from_url);
    let issue_id = match (from_key, from_url) {
        (Some(a), Some(b)) if a != b => {
            return Err(refused("the key and url name different issues"));
        }
        (Some(id), _) | (_, Some(id)) => id,
        (None, None) => return Err(refused("a key or a url is required")),
    };
    let destination = match url {
        Some(raw) => destination_from_url(context, issue_id, raw).ok_or_else(|| {
            refused(format!(
                "url must be {}: the issue must be in the {}'s Destination",
                expected_url(context, issue_id),
                target.name()
            ))
        })?,
        None => context.destination.clone(),
    };
    let issue_id_text = issue_id.to_string();
    let url = tracker_issue_url(
        context.tracker.kind,
        &context.tracker.web_base(),
        &destination,
        &issue_id_text,
    );
    Ok((
        destination,
        LinkIssue {
            destination: String::new(),
            issue_id: issue_id_text.clone(),
            key: issue_display_key(context.tracker.kind, &issue_id_text),
            url,
        },
    ))
}

/// Maps one adapter failure to the route's refusal or 503.
///
/// A refused credential or permission is the admin's problem, so it answers
/// 503, like any other Tracker failure, and not a 422 the caller cannot fix.
fn tracker_failure(error: crate::trackers::TrackerError) -> LinkServiceError {
    match error.verdict {
        Verdict::NotFound | Verdict::Gone => {
            LinkError::Refused(IssueLinkError::NotLinkable(error.detail)).into()
        }
        Verdict::Accepted
        | Verdict::RateLimited
        | Verdict::Unauthorized
        | Verdict::RepoDenied
        | Verdict::Unreachable
        | Verdict::Other => LinkServiceError::Unavailable(format!(
            "The Tracker could not check the issue; the link was not stored: {}",
            error.detail
        )),
    }
}

/// The fixed arguments one link service call shares.
struct LinkCall<'a> {
    db: &'a DatabaseConnection,
    access: &'a AccessScope,
    caller: &'a Caller,
    ip: Option<&'a str>,
    target: EntityKind,
    target_id: i64,
    replace: bool,
    reads: &'a ReadSettings,
}

/// Stores a forge link built without a credential.
async fn link_uncredentialled(
    call: &LinkCall<'_>,
    context: &LinkContext,
    input: LinkInput<'_>,
) -> Result<LinkedOut, LinkServiceError> {
    let (destination, mut link) = build_without_credential(context, call.target, input)?;
    link.destination = destination.clone();
    if destination.eq_ignore_ascii_case(&context.destination)
        && let Ok(number) = link.issue_id.parse::<i64>()
    {
        return issue_links::link_issue(
            call.db,
            call.access,
            call.caller,
            call.ip,
            call.target,
            call.target_id,
            number,
            input.url,
            call.replace,
            call.reads,
        )
        .await
        .map_err(Into::into);
    }
    Ok(issue_links::link_issue_found(
        call.db,
        call.access,
        call.caller,
        call.ip,
        call.target,
        call.target_id,
        link,
        call.replace,
        call.reads,
    )
    .await?)
}

/// Checks a plugin issue against its contract and stores the link.
async fn link_plugin_with_client(
    call: &LinkCall<'_>,
    context: &LinkContext,
    client: &dyn crate::trackers::Tracker,
    input: LinkInput<'_>,
) -> Result<LinkedOut, LinkServiceError> {
    let url = input
        .url
        .map(strip_wire_whitespace)
        .filter(|url| !url.is_empty());
    let key = input
        .key
        .map(strip_wire_whitespace)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            input
                .number
                .filter(|number| *number > 0)
                .map(|number| number.to_string())
        });
    if key.is_none()
        && url.is_none()
        && let Some(number) = input.number
        && !(1..=MAX_ISSUE_NUMBER).contains(&number)
    {
        return Err(refused(format!(
            "number must be between 1 and {MAX_ISSUE_NUMBER}"
        )));
    }
    if key.is_none() && url.is_none() {
        return Err(refused("a key or a url is required"));
    }
    if let Some(raw) = url {
        let parsed = url::Url::parse(raw).ok().filter(|parsed| {
            matches!(parsed.scheme(), "http" | "https") && parsed.host().is_some()
        });
        if parsed.is_none() || raw.chars().any(char::is_control) {
            return Err(refused("url must be an absolute http:// or https:// URL"));
        }
    }
    let destination = context.destination.clone();
    let found = match client.find_issue(&destination, key.as_deref(), url).await {
        Ok(found) => found,
        Err(error) => return Err(tracker_link_error(call, context, error).await),
    };
    Ok(issue_links::link_issue_found(
        call.db,
        call.access,
        call.caller,
        call.ip,
        call.target,
        call.target_id,
        LinkIssue {
            destination,
            issue_id: found.issue_id,
            key: found.key,
            url: found.url,
        },
        call.replace,
        call.reads,
    )
    .await?)
}

/// Records one Tracker failure unless the issue itself is missing.
async fn tracker_link_error(
    call: &LinkCall<'_>,
    context: &LinkContext,
    error: crate::trackers::TrackerError,
) -> LinkServiceError {
    if !matches!(error.verdict, Verdict::NotFound | Verdict::Gone) {
        let now = call.reads.clock.now().with_timezone(&Utc);
        let _ = flakeradar_db::trackers::mark_tracker_error(
            call.db,
            context.tracker.id,
            now,
            &error.detail,
        )
        .await;
    }
    tracker_failure(error)
}

/// Checks the issue against a ready Tracker client and stores the link.
async fn link_with_client(
    call: &LinkCall<'_>,
    context: &LinkContext,
    client: &dyn crate::trackers::Tracker,
    input: LinkInput<'_>,
) -> Result<LinkedOut, LinkServiceError> {
    if context.tracker.kind == TrackerKind::Plugin {
        return link_plugin_with_client(call, context, client, input).await;
    }
    let url = input
        .url
        .map(strip_wire_whitespace)
        .filter(|url| !url.is_empty());
    let key = input
        .key
        .map(strip_wire_whitespace)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            input
                .number
                .filter(|number| *number > 0)
                .map(|n| n.to_string())
        });
    if key.is_none()
        && url.is_none()
        && let Some(number) = input.number
        && !(1..=MAX_ISSUE_NUMBER).contains(&number)
    {
        return Err(refused(format!(
            "number must be between 1 and {MAX_ISSUE_NUMBER}"
        )));
    }
    let (destination, key, url) = if let Some(raw) = url {
        let issue_id = key
            .as_deref()
            .and_then(parse_key_id)
            .or_else(|| id_from_url(raw))
            .ok_or_else(|| refused("a key or a url is required"))?;
        let destination = destination_from_url(context, issue_id, raw).ok_or_else(|| {
            refused(format!(
                "url must be {}: the issue must be in the {}'s Destination",
                expected_url(context, issue_id),
                call.target.name()
            ))
        })?;
        (destination, key, Some(raw))
    } else {
        if key.is_none() {
            return Err(refused("a key or a url is required"));
        }
        (context.destination.clone(), key, None)
    };
    let mut result = client.find_issue(&destination, key.as_deref(), url).await;
    let mut destination = destination;
    if result
        .as_ref()
        .is_err_and(|error| error.verdict == Verdict::NotFound)
        && url.is_none()
        && !destination.eq_ignore_ascii_case(&context.repo)
        && let Ok(found) = client.find_issue(&context.repo, key.as_deref(), None).await
    {
        destination = context.repo.clone();
        result = Ok(found);
    }
    let found = match result {
        Ok(found) => found,
        Err(error) => {
            if !matches!(error.verdict, Verdict::NotFound | Verdict::Gone) {
                let now = call.reads.clock.now().with_timezone(&Utc);
                let _ = flakeradar_db::trackers::mark_tracker_error(
                    call.db,
                    context.tracker.id,
                    now,
                    &error.detail,
                )
                .await;
            }
            return Err(tracker_failure(error));
        }
    };
    if !destination.eq_ignore_ascii_case(&context.destination)
        && !destination.eq_ignore_ascii_case(&context.repo)
    {
        return Err(refused(format!(
            "the issue must be in the Repo itself or in the {}'s Destination",
            call.target.name()
        )));
    }
    Ok(issue_links::link_issue_found(
        call.db,
        call.access,
        call.caller,
        call.ip,
        call.target,
        call.target_id,
        LinkIssue {
            destination,
            issue_id: found.issue_id,
            key: found.key,
            url: found.url,
        },
        call.replace,
        call.reads,
    )
    .await?)
}

/// Links an issue by key or URL to one Test or Job.
///
/// # Errors
///
/// Returns [`LinkServiceError`] for a rule refusal, database failure or a
/// Tracker that could not answer.
#[expect(
    clippy::too_many_arguments,
    reason = "the service names the store, settings, HTTP seam, scope, caller, target and input"
)]
pub async fn link_issue(
    db: &DatabaseConnection,
    settings: &Settings,
    http: &Http,
    access: &AccessScope,
    caller: &Caller,
    ip: Option<&str>,
    target: EntityKind,
    target_id: i64,
    input: LinkInput<'_>,
    replace: bool,
    reads: &ReadSettings,
) -> Result<LinkedOut, LinkServiceError> {
    let now = reads.clock.now().with_timezone(&Utc);
    let context = issue_links::link_context(db, access, target, target_id, now).await?;
    if !context.tracker.enabled {
        return Err(refused("the Repo's Tracker is disabled"));
    }
    let loaded = registry::load_one(db, &settings.totp_keys, http, context.tracker.id)
        .await?
        .ok_or_else(|| {
            LinkError::Refused(IssueLinkError::NotFound("Tracker not found".to_owned()))
        })?;
    let call = LinkCall {
        db,
        access,
        caller,
        ip,
        target,
        target_id,
        replace,
        reads,
    };
    let Some(client) = loaded.ready() else {
        return match loaded.state {
            registry::TrackerState::NoCredential | registry::TrackerState::UnsupportedKind
                if context.tracker.kind.is_forge() =>
            {
                link_uncredentialled(&call, &context, input).await
            }
            registry::TrackerState::NoCredential => Err(refused("the Tracker has no credential")),
            registry::TrackerState::UnreadableCredential => Err(LinkServiceError::Unavailable(
                "the stored credential cannot be decrypted; enter it again".to_owned(),
            )),
            registry::TrackerState::UnsupportedKind => {
                Err(refused("this Tracker kind is not supported yet"))
            }
            registry::TrackerState::Disabled => Err(refused("the Repo's Tracker is disabled")),
            registry::TrackerState::Ready => Err(LinkServiceError::Unavailable(
                "the Tracker client did not build".to_owned(),
            )),
        };
    };
    link_with_client(&call, &context, client, input).await
}
