# Documentation site

A user-facing change MUST update the documentation site in the same PR. The PR is not finished
without it.

## What is user facing

A change is user facing when a user, an administrator, or an API or MCP client can see it:

- the dashboard, the HTTP API, the MCP tools and the command line.
- settings and their defaults, setup, upgrades and permissions.
- metrics, health checks, notifications and the report and summary actions.
- error texts and log messages that a person acts on.

Refactoring, tests and CI changes are not user facing while everything above stays the same.

If a user-facing change needs no documentation edit, say so in the PR body and give the reason.

## You changed X, update Y

Search `README.md`, `CONTEXT.md`, `docs/` and `samples/` for the old name, label, value or
message. The table gives the usual home of each subject.

| You changed | Update |
|---|---|
| Dashboard views, controls or labels | The page about that feature, mostly `docs/concepts.md`, `docs/access.md` or `docs/ci-integration.md`. Screenshots, see below. |
| HTTP API | `docs/api.md`, and the generated API reference |
| MCP tools, prompts, subscriptions or sign-in | `docs/mcp.md`, and the generated MCP tools page |
| Command line | The pages that show the command, and the generated command-line page |
| A setting or its default | `docs/configuration.md` and `.env.example`. A test fails when either one omits a setting, but it does not compare defaults. |
| Install, start-up or deployment | `docs/deployment.md`, `docker-compose.yml`, `README.md` (*Quick start*) |
| A step that an upgrade needs | An upgrade page for that release, like `docs/upgrading-to-0.5.md` |
| Users, tokens, Scopes, permissions, login or Audit log | `docs/access.md`, `docs/access-reference.md` |
| Metrics or health checks | `docs/monitoring.md` |
| Notifications | `docs/notifications.md` |
| GitHub issue filing or Issue links | `docs/github-issues.md` |
| Uploads, job reports or `actions/` | `docs/ci-integration.md`, `samples/` |
| Scoring, quarantine or Failure categories | `docs/concepts.md` |
| A domain term | `CONTEXT.md`, which the site shows as the glossary |
| An error text, or how a failure shows or is repaired | The runbook in `docs/runbooks/` |
| What FlakeRadar does, in summary | `README.md` (*What it does*), `site/index.md` |

## Generated reference pages

Do not edit these pages. `site/_ext/generate.py` builds them from committed files. Change the
source in the code, then record the file again.

| Page | Committed file |
|---|---|
| HTTP API and HTTP API endpoints | `frontend/openapi.json` |
| MCP tools | `crates/flakeradar/tests/fixtures/mcp-tools-list.json` |
| Command line | `crates/flakeradar/tests/fixtures/cli/help.txt` |

```bash
FLAKERADAR_RECORD_SNAPSHOTS=1 cargo nextest run --all-features -E 'binary(contract) | binary(junit_corpus) | binary(cli_help)'
```

Review the diff. [CONTRIBUTING](../../CONTRIBUTING.md#snapshots) says what each test records.
All the other pages are written by hand.

## New pages and images

- Add a new page to a `toctree` in `site/index.md`.
- Add a new runbook to that `toctree` and to the table in `docs/runbooks/index.md`.
- Put images in `docs/images/`. No script takes the screenshots. Take them by hand from a
  server with the demo data of `samples/simulate_ci.py`. Replace each screenshot that no longer
  matches the dashboard.

Write all text with the `unslop` skill.

## Check

```bash
scripts/docs-site.sh        # build and check the site
scripts/docs-site.sh test   # tests for the site tools
```

The CI job `Documentation site` runs both. It finds broken links and anchors, pages that are in
no `toctree`, and build warnings. It does NOT find:

- text or a screenshot that is out of date.
- a feature that has no documentation.
- a wrong command, setting name or default in the text.
- a runbook that is absent from the table in `docs/runbooks/index.md`.

Read the pages you touched against the code.

## When readers see it

`.github/workflows/pages.yml` publishes the site on a release tag `vX.Y.Z`, or when a person
runs it by hand. A merge to `main` does not publish, so the site shows the change after the next
release. GitHub readers see `README.md` and `docs/` on `main` at once. See
[Publishing the documentation site](../publishing-the-site.md).
