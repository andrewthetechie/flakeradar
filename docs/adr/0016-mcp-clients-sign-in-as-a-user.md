---
status: proposed
---

# MCP clients sign in as a User, through FlakeRadar's own OAuth server

An MCP client used to send the shared API token, so nobody could tell whose agent
linked an issue. A client now acts for a **User**: it opens a browser, the User logs
in to FlakeRadar and approves it, and the client gets tokens of its own. It can do
what its User can within the MCP tools, or only read when the User chose that. The
**Audit log** names both the User and the client.

FlakeRadar is its own authorization server, because it has no outside identity
provider and MCP clients expect the OAuth flow. It accepts Client ID Metadata
Documents, which the MCP specification prefers, and Dynamic Client Registration,
which that specification deprecates but clients still use.

## Considered Options

- **A personal token pasted into the client:** rejected. It is far less work, but it
  is a long-lived secret on a laptop, and it skips the User's second factor.
- **API tokens on the MCP endpoint:** rejected. The agent's actions could not be tied
  to a person.

## Consequences

- An agent with no person to approve it cannot use the MCP server. It uses the API
  with an API token.
- MCP sign-in needs the public URL to be set, over HTTPS or on a loopback host.
- Quarantine stays outside the MCP tools, whatever the User may do.
