# Map a plugin to Jira or Linear

FlakeRadar has no built-in Jira or Linear Tracker. A plugin can connect to
either system and implement the [Tracker plugin API v1](tracker-plugins.md).
The plugin holds the Jira or Linear credential. FlakeRadar stores only the
shared Bearer token that it sends to the plugin.

## Jira

Use Jira REST API v3 with Basic authentication: the account email and an API
token. Keep that credential in the plugin.

- **Destination:** the Jira project key, such as `QA`.
- **Stable `id`:** the top-level `id` of the issue bean, a numeric string such
  as `10001`. It stays the same when the issue moves project.
- **`key`:** the top-level `key`, such as `QA-42`.
- **`url`:** `{base}/browse/{key}`.
- **`status_name`:** the status name, such as `In Progress`.

Create an issue with `POST /rest/api/3/issue`. Send `fields.project.key` and
the configured or default issue type. Put the title in `fields.summary`, the
Markdown body as Atlassian Document Format (ADF) in `fields.description`, and
the Tracker issue label in `fields.labels`. Convert the Markdown to ADF:
paragraphs, headings, ordered and unordered lists, fenced code blocks, inline
marks and links. Add a comment with `POST /rest/api/3/issue/{key}/comment`,
also as ADF.

Close an issue through a workflow transition. Read `GET
/rest/api/3/issue/{key}/transitions` and choose a transition whose
`to.statusCategory.key` is `done`.

- `completed`: send a resolution such as `Done` when the transition requires or
  accepts one.
- `declined`: send the configured declined resolution. The common Jira names
  are `Won't Do` and `Won't Fix`. Make the name a plugin setting.
- `none`: omit the resolution field, or send it as `null` when the transition
  allows that.

Reopen with a transition to a status in the `new` or `indeterminate` category.
The reopen transition must clear the resolution itself. Use a workflow
post-function, or a transition screen where the plugin sends `resolution:
null`. The API cannot clear the resolution in every workflow. An already closed
issue keeps its reason. An already open issue stays open.

Read states with `GET /rest/api/3/issue/{key}?fields=status,resolution,project`.
For a batch, use `POST /rest/api/3/issue/bulkfetch` with `issueIdsOrKeys` and
`fields: ["status", "resolution", "project"]`. It accepts up to 1000 issues
when `fields` names explicit fields. As another batch query,
`/rest/api/3/search/jql` needs a bounded JQL such as `key in (QA-1, QA-2)` and
an explicit `fields` list, because it returns only ids by default. The old
`/rest/api/3/search` answers `410`.

A plugin reports an issue as closed when `fields.status.statusCategory.key` is
`done`, and as `declined` when its resolution matches the configured declined
resolution. Never derive closed from the presence of a resolution, because a
reopen can leave it set. Report other issues as open. Find one issue by `id` or
`key` within the project. Report `404` for a missing issue or one outside the
Destination. When the issue exists but the project differs from the Destination,
report `moved` with the new project key. If an issue lookup returns `404`, probe
the project readability before you report `not_found`, so lost access does not
clear a live link.

## Linear

Use the Linear GraphQL API with the plugin's API key or OAuth token.

- **Destination:** the Linear team key, such as `ENG`.
- **Stable `id`:** the issue UUID.
- **`key`:** the issue `identifier`, such as `ENG-123`.
- **`url`:** the issue `url`.
- **`status_name`:** the workflow state name.

Create an issue with the `issueCreate` mutation. Resolve the Destination team
key to its `teamId`, and send `title`, a Markdown `description` and `labelIds`.
Find the team label for the Tracker issue label or create it. Add a comment
with `commentCreate`.

Close an issue with `issueUpdate` and set `stateId` to a workflow state whose
type is `completed`. For `declined`, use a workflow state whose type is
`canceled`. Reopen with the first workflow state of type `unstarted`, `backlog`
or `started`. An already closed issue keeps its reason. An already open issue
stays open.

Read states with a query such as
`issues(filter: {id: {in: [...]}}, includeArchived: true)`. Map `completed` to
completed. Map `canceled` and `duplicate` to declined unless the plugin
configures `duplicate` to report `none`. Map `backlog`, `unstarted`, `started`
and `triage` to open. `issues` hides archived issues unless `includeArchived`
is true. Linear archives completed issues automatically. Report an archived
issue by its state type. Find an issue with `issue(id:)` by UUID or identifier,
or parse the `/issue/<identifier>` URL. The issue must be in the Destination
team. When the issue exists but its team key differs, report `moved` with the
new team key. `issue(id:)` can return archived issues in the current schema.
Report `not_found` only when `issue(id:)` and `issues` both lack the UUID.

## Rules that apply to both

- Answer every GraphQL or REST error as RFC 9457 Problem Details. Do not turn a
  transport error, an authentication error or a GraphQL error into `not_found`
  or an open state.
- If Linear returns HTTP `429`, or Jira returns `429`, include `Retry-After` in
  the Problem answer and map it to the contract's rate limit.
- Keep idempotency records durably in the plugin or in the target system. Store
  the key, operation and first accepted result. Keep the record while the issue
  or comment exists and for at least 24 hours after the first accepted answer.
- Keep the Jira or Linear credential out of FlakeRadar. Configure the shared
  Bearer token in both the plugin and the FlakeRadar Tracker credential field.
