//! The `list_projects` tool: the Projects of one Repo.
//!
//! The name, title, description, argument schema and annotations are the wire
//! contract that the `tools/list` snapshot of `tests/contract.rs` pins, so they stay
//! literals here.

// Rust guideline compliant 2026-07-21

use rmcp::model::ToolAnnotations;
use serde::Deserialize;
use serde_json::{Value, json};

use flakeradar_db::reads;

use crate::mcp::{
    BoxFuture, McpServer, ToolAnswer, ToolFailure, ToolResult, parse, read_only, scope,
};

/// The tool's name on the wire.
pub(super) const NAME: &str = "list_projects";
/// The title a client shows.
pub(super) const TITLE: &str = "List Projects";
/// The description a client shows.
pub(super) const DESCRIPTION: &str = "List the Projects (test suites) of one Repo, e.g. repo='owner/name' or repo='group/subgroup/name'.";

/// Whether this tool answers a list, wrapped in `{"result": …}`.
///
/// The definition's output schema, the answer's `_meta` and the shape the handler
/// answers in all come from this one statement, so a tool cannot declare a list
/// and answer an object.
pub(super) const LISTS: bool = true;

/// The arguments `list_projects` takes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListProjectsArgs {
    /// The Repo's `owner/name` or `group/subgroup/name`.
    repo: String,
}

/// The fields `ListProjectsArgs` accepts, as serde names them.
#[cfg(test)]
pub(super) fn accepted_fields() -> &'static [&'static str] {
    super::record_fields::<ListProjectsArgs>()
}

/// The tool's argument schema.
pub(super) fn input_schema() -> Value {
    json!({
        "additionalProperties": false,
        "properties": {"repo": {"type": "string"}},
        "required": ["repo"],
        "type": "object",
    })
}

/// The annotations a read-only tool carries.
pub(super) fn annotations() -> ToolAnnotations {
    read_only()
}

/// Runs the tool over its arguments.
pub(super) fn call(server: &McpServer, arguments: Value) -> BoxFuture<'_, ToolResult> {
    Box::pin(async move {
        let ListProjectsArgs { repo } = parse(arguments)?;
        let scope = scope(server, &repo, None)?;
        let name = scope.repo().unwrap_or_default();
        let list_scope = reads::Scope::for_access(server.caller().scope.clone());
        for found in reads::list_repos(server.pool(), &list_scope).await? {
            if found.name == name {
                return ToolAnswer::shaped(LISTS, &found.projects);
            }
        }
        Err(ToolFailure::Tool(format!(
            "Unknown repo '{name}'. Call list_repos to see what exists."
        )))
    })
}
