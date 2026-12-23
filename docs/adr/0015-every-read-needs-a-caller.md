---
status: proposed
---

# Every request for Repo data needs a Caller

FlakeRadar had one shared API token, and its read APIs, the quarantine toggle and
the acknowledge toggle were open by design (ADR 0010), on the assumption of a
private network. With **Users**, and **Scopes** that hide a Repo, an open read API
would answer what the login page refuses. So the dashboard, the API, the MCP server
and `/metrics` all need a **Caller**. Only the login page, the health checks and the
API description stay open, and there is no setting for anonymous reads.

This replaces the parts of ADR 0010 that call reads and quarantine unauthenticated.

## Considered Options

- **A login for the web UI alone:** rejected. The same data stays readable through
  the API, so a Scope would hide nothing.
- **A setting that allows anonymous reads:** rejected. Every read would need a
  second, scopeless path, and one wrong value would expose every Repo.
- **A Scope per Project:** rejected. Jobs and Pipelines belong to a Repo, so a
  Project's Scope would need its own rule for them.

## Consequences

- The shared `FLAKERADAR_API_TOKEN` goes away in the same release, with no transition
  period. There is one install, and its operator replaces the CI secrets by hand.
- A script that reads the API without a token stops working.
- Prometheus needs an API token with a Scope of all Repos to scrape `/metrics`.
- A Repo outside the Scope does not leak. A by-id read or write answers 404, not 403. A list, count or search covers only the Repos in the Scope, and the failures endpoint answers 404.
