//! The `link_issue` tool: records that an issue tracks a Test or Job.
//!
//! The name, title, description, argument schema and annotations are the wire
//! contract that the `tools/list` snapshot of `tests/contract.rs` pins, so they stay
//! literals here.

// Rust guideline compliant 2026-07-21

use rmcp::model::ToolAnnotations;
use serde::Deserialize;
use serde_json::{Value, json};

use flakeradar_db::issue_links::{IssueLinkError, LinkError};

use crate::trackers::links::{LinkInput, LinkServiceError};

use crate::mcp::{
    BoxFuture, McpServer, ToolAnswer, ToolFailure, ToolResult, lax_boolean, lax_optional_integer,
    nullable, one_target, parse,
};

/// The tool's name on the wire.
pub(super) const NAME: &str = "link_issue";
/// The title a client shows.
pub(super) const TITLE: &str = "Link Issue";
/// The description a client shows.
pub(super) const DESCRIPTION: &str = "Record that an issue tracks a flaky test or job. Pass its
number or key (#12) or its url, and exactly one of test_id or job_id. The issue
must be on the Repo's Tracker, in the Repo itself or in its Destination.
When the Tracker has a credential, FlakeRadar reads the issue before storing
the link; if the Tracker cannot answer, the link is not stored and the call
fails. FlakeRadar then shows the issue and files none of its own, and clears
the link when the issue closes. Fails when a different issue is already linked,
unless replace=True. Returns the test or job.";

/// Whether this tool answers a list, wrapped in `{"result": …}`.
///
/// The definition's output schema, the answer's `_meta` and the shape the handler
/// answers in all come from this one statement, so a tool cannot declare a list
/// and answer an object.
pub(super) const LISTS: bool = false;

/// The arguments `link_issue` takes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkIssueArgs {
    /// The issue number, the legacy spelling of the key.
    #[serde(default, deserialize_with = "lax_optional_integer")]
    number: Option<i64>,
    /// The issue's display key, such as `12` or `#12`.
    #[serde(default)]
    key: Option<String>,
    /// The Test to link, when the target is a Test.
    #[serde(default, deserialize_with = "lax_optional_integer")]
    test_id: Option<i64>,
    /// The Job to link, when the target is a Job.
    #[serde(default, deserialize_with = "lax_optional_integer")]
    job_id: Option<i64>,
    /// Whether a different linked issue may be replaced.
    #[serde(default, deserialize_with = "lax_boolean")]
    replace: bool,
    /// The issue's url, which must name the target's own Repo or Destination.
    #[serde(default)]
    url: Option<String>,
}

/// The fields `LinkIssueArgs` accepts, as serde names them.
#[cfg(test)]
pub(super) fn accepted_fields() -> &'static [&'static str] {
    super::record_fields::<LinkIssueArgs>()
}

/// The tool's argument schema.
pub(super) fn input_schema() -> Value {
    json!({
        "additionalProperties": false,
        "properties": {
            "job_id": nullable("integer"),
            "key": nullable("string"),
            "number": nullable("integer"),
            "replace": {"default": false, "type": "boolean"},
            "test_id": nullable("integer"),
            "url": nullable("string"),
        },
        "anyOf": [
            {"required": ["number"]},
            {"required": ["key"]},
            {"required": ["url"]},
        ],
        "type": "object",
    })
}

/// The annotations `link_issue` carries: additive, repeatable, closed-world.
pub(super) fn annotations() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(false)
        .idempotent(true)
        .open_world(false)
}

/// Runs the tool over its arguments.
pub(super) fn call(server: &McpServer, arguments: Value) -> BoxFuture<'_, ToolResult> {
    Box::pin(async move {
        let args: LinkIssueArgs = parse(arguments)?;
        let (kind, id) = one_target(args.test_id, args.job_id)?;
        let input = LinkInput {
            number: args.number,
            key: args.key.as_deref(),
            url: args.url.as_deref(),
        };
        let linked = match crate::trackers::links::link_issue(
            server.pool(),
            server.settings(),
            server.http(),
            &server.caller().scope,
            server.caller(),
            server.client_ip(),
            kind,
            id,
            input,
            args.replace,
            &server.read_settings(),
        )
        .await
        {
            Ok(linked) => linked,
            Err(LinkServiceError::Link(LinkError::Refused(IssueLinkError::NotFound(detail)))) => {
                server.deny_miss("issue.link", flakeradar_db::audit::Target::from(kind), id);
                return Err(ToolFailure::Missing(detail));
            }
            Err(LinkServiceError::Link(error)) => return Err(error.into()),
            Err(LinkServiceError::Unavailable(detail)) => return Err(ToolFailure::Tool(detail)),
        };
        ToolAnswer::shaped(LISTS, &linked)
    })
}
