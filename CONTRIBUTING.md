# Contributing to FlakeRadar

Domain terms (Repo, Project, Report, Run, Execution, flaky/suspect/stable, …)
are defined in [CONTEXT.md](CONTEXT.md). Architecture decisions are in
[docs/adr/](docs/adr/). The [design notes](#design-notes) below link to each one. Use the same words in code, UI text and docs.

Rust code follows [docs/agents/code-standards-rust.md](docs/agents/code-standards-rust.md):
the lint set, the error type per crate, and the testing rules.

## Dev setup

FlakeRadar is one Rust binary plus PostgreSQL. The React app stays a separate
project in `frontend/`.

```bash
# PostgreSQL listens on loopback only, with a password generated for this container.
PG_PASSWORD="$(openssl rand -hex 24)"
docker run -d --name flakeradar-pg -p 127.0.0.1:5432:5432 \
  -e POSTGRES_USER=flakeradar -e POSTGRES_PASSWORD="$PG_PASSWORD" -e POSTGRES_DB=flakeradar \
  postgres:19-alpine
DATABASE_URL="postgresql://flakeradar:$PG_PASSWORD@127.0.0.1:5432/flakeradar"

# The server. The crate embeds frontend/dist when it exists, so build the
# dashboard first if you want it served from the binary; `cargo` never runs npm.
(cd frontend && npm ci && npm run build)
FLAKERADAR_DATABASE_URL="$DATABASE_URL" \
  cargo run -p flakeradar -- admin create admin   # prompts for a password
FLAKERADAR_DATABASE_URL="$DATABASE_URL" \
  cargo run -p flakeradar

# Frontend, with hot reload against the server above
cd frontend && npm install && npm run dev
```

`flakeradar --version` prints the workspace version, and
`flakeradar healthcheck` probes `/api/health` for the container's `HEALTHCHECK`.

## Test gate

All must pass before a PR is merged. CI runs the same commands, in the `rust`
and `frontend` jobs of `.github/workflows/ci.yml`. The dashboard's two
Playwright suites are also required; their commands are under "Dashboard tests
(Playwright)" below, because each needs a built `frontend/dist` first.

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo nextest run --all-features --profile ci   # needs Docker or FLAKERADAR_TEST_DATABASE_URL
cargo test --doc --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features --document-private-items --workspace
cargo audit
cd frontend && npm run typecheck && npm run lint && npm run format:check && npm test
```

The Rust tests need a PostgreSQL server. Without a `FLAKERADAR_TEST_DATABASE_URL`
they start one with the `docker` command line: `flakeradar-test-support` runs one
`postgres:19-alpine` container named `flakeradar-test-postgres`, reuses it across
runs and across every test process, and every test then clones a migrated
template database of its own. The major is the one stated once in
`.github/postgres-version`, so bump that file and the image follows; a container
left over from another major is refused, not recreated, and the failure names the
`docker rm -f flakeradar-test-postgres` command that clears it. Set
`FLAKERADAR_TEST_DATABASE_URL=postgresql://…` to run them against an existing
(throwaway!) server instead, with no Docker at all; their databases are created
and dropped per test. `scripts/smoke.sh <binary> <database-url>` exercises a
built binary end to end — every route, an ingest that reaches
`processed`, `/docs`, MCP `tools/list` and the `/metrics` series — and is what
the release matrix runs on each of the five targets.

Each CI job that needs a database starts its own through
`.github/actions/test-postgres`, fresh per job, on the PostgreSQL major
`.github/postgres-version` names. The action assigns the connection URL to the
environment variable the job already reads.

## Documentation site

The documentation site (https://andrewthetechie.github.io/flakeradar/) builds
from the tracked Markdown, the OpenAPI document, the recorded MCP `tools/list`
answer and a CLI help snapshot; nothing is edited by hand for the site.

A change that a user, an administrator or an API or MCP client can see must
update the site in the same PR.
[docs/agents/documentation-site.md](docs/agents/documentation-site.md) says
which files to change and how to check them.

```bash
scripts/docs-site.sh           # generate, build and check everything
scripts/docs-site.sh preview   # serve it at http://127.0.0.1:8410/flakeradar/
scripts/docs-site.sh test      # unit tests for the generators and checks
```

The build needs `uv` (it creates the untracked `site/.venv` from the
committed `uv.lock`) and writes under `target/`. The site reaches `docs/`
through symlinks (`site/docs`, `site/glossary.md`, and the generated-page
links); on Windows, turn on Developer Mode and `git config core.symlinks
true`, or build in WSL. Publishing runs from release tags; see
[docs/publishing-the-site.md](docs/publishing-the-site.md). The
`Documentation site` CI job builds and checks a PR that touches the site's
inputs the same way; Sphinx runs with warnings as errors, so a broken link
or anchor fails it.

### Rust coverage

CI measures line and branch coverage on a pinned nightly with
`cargo-llvm-cov`, against `coverage-floor.json` at the repo root:

```bash
rustup toolchain install nightly-2026-10-25 --profile minimal -c llvm-tools-preview
cargo +nightly-2026-10-25 llvm-cov nextest --branch --all-features --profile ci --html
```

The floors are the measured totals, rounded down, and they ratchet: a PR fails
when either total is below the newest coverage artifact the base branch uploaded
(`rust-coverage`), and a PR that adds tests raises the floors in the same
change. A total below the baseline is a failure only when the PR also leaves more
lines or branches uncovered than the baseline did, so a refactor that deletes
covered code lowers the percentage without failing: the suite still covers every
line and branch the PR left. Never lower a floor, and never add an `#[ignore]`
or a `coverage(off)` to make a gate pass.

`#[cfg_attr(coverage_nightly, coverage(off))]` is limited to code a test
process cannot run (the process edge in `main.rs`, signal wiring).

### Snapshots

Some tests compare a whole answer with a committed file, so that a change to a
published contract shows up in review:

| Test | Files |
| --- | --- |
| `crates/flakeradar/tests/contract.rs` | the OpenAPI document in `frontend/openapi.json`, which `frontend/src/api.contract.test.ts` checks the dashboard's wire shapes against, the MCP `initialize` and `tools/list` answers under `crates/flakeradar/tests/fixtures/`, and the `instructions` sentence alone in `tests/parity/golden/mcp/05.json` |
| `crates/flakeradar/tests/cli_help.rs` | the `--help` text of every subcommand in `crates/flakeradar/tests/fixtures/cli/help.txt`, which the documentation site's command-line page renders |
| `crates/flakeradar-core/tests/junit_corpus.rs` | what the parser answers for each report in `crates/flakeradar-core/tests/fixtures/junit/`, with each Test fingerprint and Failure category |

After an intended change, rewrite the files and review the diff:

```bash
FLAKERADAR_RECORD_SNAPSHOTS=1 cargo nextest run --all-features -E 'binary(contract) | binary(junit_corpus) | binary(cli_help)'
```

To add a parser case, put the report under `fixtures/junit/` and run the same
command.

### Frontend coverage

Vitest measures v8 coverage when `CI` is set; local `npm test` stays fast. To
measure coverage and write the JSON summary locally:

```bash
cd frontend
npx vitest run --coverage.enabled --coverage.reporter=text --coverage.reporter=json-summary
```

CI fails the frontend job in two cases:

- Statements, branches, functions or lines is below its threshold in
  `frontend/vite.config.ts`. The thresholds are the measured baseline, rounded
  down. Raise them as coverage grows. Never lower them.
- On a PR, any of the four falls below the newest coverage artifact the base
  branch uploaded (`frontend-coverage`) at two decimals **and** leaves more
  items uncovered than that baseline did. Each push to `main` uploads
  `coverage-summary.json` as the `frontend-coverage` artifact. A fall that only
  follows a smaller total passes: a refactor that deletes covered code leaves
  nothing newly uncovered.

`scripts/coverage-gate.mjs` runs the same no-decrease check locally on two
summaries (no floor file is passed, so the Rust floors in `coverage-floor.json`
do not apply):

```bash
node scripts/coverage-gate.mjs \
  frontend/test-results/coverage/coverage-summary.json \
  --baseline path/to/base-coverage-summary.json
```

Pass `--baseline-artifact <name>` instead of `--baseline <path>` to fetch the
newest unexpired artifact on `BASE_REF` with `gh` (uses `GH_TOKEN` and
`GITHUB_REPOSITORY`). When `BASE_REF` has no baseline, the gate prints a notice
and applies only the floors.

## Dashboard tests (Playwright)

Two Chromium projects, both against the built `frontend/dist`, both in
`frontend/`. Vitest covers the components; these cover the running dashboard, and
CI's `Frontend UI (Playwright, mocked)`, `Dashboard e2e (Playwright, mock
install)` and `Provider login (Playwright, Keycloak)` jobs are what keep it
working.

```bash
cd frontend
npm ci && npm run build
npx playwright install chromium     # once; the version is pinned in package.json

npx playwright test --project=ui    # dist, with every /api/* call mocked from e2e/fixtures/
npx playwright test --project=e2e   # the real binary, a throwaway postgres and a digest-pinned Keycloak, seeded by samples/simulate_ci.py
```

`--project=e2e` needs a built binary as well as `dist`, because it loads the
page out of the binary rather than from a dev server, so run `cargo build -p
flakeradar` after `npm run build` (`build.rs` embeds whatever `frontend/dist`
held at build time). It then starts and stops everything itself: one
`postgres:19-alpine` container, one `quay.io/keycloak/keycloak` container (realm
imported from `e2e/fixtures/keycloak-realm.json`), the server, the seed, and the
teardown removes both containers. To hold that same install open while writing a test, run `node
e2e/scripts/start-mock-install.mjs` and stop it with Ctrl-C; `node
e2e/scripts/serve-dist.mjs` is the `ui` project's static server on its own.

## Database migrations

The schema is created by one baseline SQL file,
`crates/flakeradar-db/migrations/0001_baseline.sql`, which
`crates/flakeradar-db/src/migration.rs` embeds and applies under an advisory
lock. The entities under `crates/flakeradar-db/src/entities/` are generated from
a migrated database, never written by hand.

To change the schema:

1. Add a new numbered SQL file beside the baseline and register it in the
   migration set.
2. Apply it to a scratch database and regenerate the entities:

```bash
export FLAKERADAR_TEST_DATABASE_URL=postgresql://flakeradar:flakeradar@localhost:5432/scratch
cargo run -q -p flakeradar-db --example migrate -- "$FLAKERADAR_TEST_DATABASE_URL"
cargo install sea-orm-cli --version 2.0.4 --locked   # once
sea-orm-cli generate entity \
  --database-url "$FLAKERADAR_TEST_DATABASE_URL" \
  --output-dir crates/flakeradar-db/src/entities \
  --with-prelude none
```

3. Commit the SQL, the regenerated entities and the query changes together. CI
   regenerates the entities from a migrated database and fails on a diff, so a
   schema change that the entities do not reflect cannot land.

Constraint and index names are part of the schema: a new migration keeps the
naming convention of the baseline.

## Dependency updates

Renovate opens the dependency PRs. `renovate.json5` holds the policy and
`.github/workflows/renovate.yml` starts a run every three days, plus once more
each time CI finishes on a Renovate PR, so a green PR merges on its own.

Updates are grouped by package type, so a cycle costs one CI run per type
rather than one per package:

| PR | Covers |
| --- | --- |
| rust dependencies | every crate in `Cargo.toml`/`Cargo.lock`, plus the `cargo-audit` and `sea-orm-cli` pins in `ci.yml` |
| rust toolchain | `rust-toolchain.toml`, the Dockerfile's `rust:` builder image, `rust-version` in `Cargo.toml`, and the README badge |
| javascript dependencies | everything in `frontend/package.json` |
| github actions | every `uses:` reference, and the `node-version`, `python-version` and `runs-on` pins in the workflows |
| python docs site | everything in `site/pyproject.toml`, plus the `uv` version the workflows pin |
| docker images | the Dockerfile stages, `docker-compose.yml`, and any container image a workflow pins |

A major bump rides in the same PR as the rest of its group. CI is the only
gate: nothing merges on a pending or failing run, so a bump that breaks the
build stays red until someone looks at it. The `main: CI gate` ruleset requires
every CI check before a merge and bypasses for the repository-admin role, so
direct pushes to `main` still work; merges are squash-only. An advisory reported
by OSV or by GitHub's dependency graph still gets its own small PR, so a
security fix does not wait behind a major. `samples/` is excluded, because those
pins are test inputs rather than a choice about which version runs.

The workflow needs a `RENOVATE_TOKEN` repository secret: a classic personal
access token with the `repo` and `workflow` scopes, or a GitHub App token with
Contents, Pull requests, Issues and Workflows write. A token is required
because a PR opened with the workflow's own `GITHUB_TOKEN` does not trigger CI,
which would leave every Renovate PR unmergeable.

To force a cycle, run the `Renovate` workflow from the Actions tab; set its
`logLevel` input to `debug` when a PR that should have appeared did not.

## Architecture

```
crates/
  flakeradar-core/        pure logic and DTOs: no database, no network
    parsing.rs            JUnit parsing: identity, Location, Failure details, retries
    identity.rs           the Test fingerprint, which must stay stable
    scoring.rs            flip score, same-SHA proof and score rounding
    classify.rs           Failure category rules
    notify.rs             render a Notification from a Tier change
    dto.rs                every request and response body, with utoipa schemas
    text.rs, helpers.rs   the string and cap rules behaviour depends on
  flakeradar-db/          baseline migration, entities, queries, processing
    migration.rs          the migration set and the foreign-database refusal
    report_intake.rs      queue a Report, duplicate detection, the queue reads
    processing.rs         one Report -> one Run (or Job executions), rescoring
    attribution.rs        explained vs unexplained Job failures
    filing.rs             the rows the issue filer selects
    metrics.rs            the readiness probe's and the scrape's reads
    score_history.rs      daily Score history, trend
    reads.rs              every read: leaderboards, summaries, detail, failures
    issue_links.rs        set or clear a Test's or Job's Issue link
    deletes.rs            admin delete of a Repo or Project (cascade)
    retention.rs          pruning
    connect.rs, error.rs  the pool, the statement timeout, the error type
  flakeradar-test-support/ test databases and factories (dev-dependency only)
  flakeradar/             Axum, MCP, workers, the GitHub and webhook clients, the binary
    app.rs                the router and the 404/405/trailing-slash rules
    routes/               reports (ingest, queue), reads, issues, admin, ops
    extract.rs            the 422 query/path/JSON extractors
    mcp/                  the MCP server (rmcp): the transport, one file per tool
    worker.rs             the single Report processor (Postgres advisory lock)
    github/               the GitHub client, one file per responsibility:
                          client, policy, bodies, filing, sync, notes
    github_worker.rs      the task that files and syncs on the leader
    webhooks.rs           the Notification delivery task
    assets.rs             the embedded dashboard (rust-embed)
    settings.rs, cli.rs   every FLAKERADAR_* setting, and the command line
frontend/   React 18 + Vite + TypeScript, Vitest; embedded at build time
samples/    CI snippets and a demo-data simulator
```

## Building with the embedded frontend

`crates/flakeradar/build.rs` sets `cfg(has_frontend)` when
`frontend/dist/index.html` exists and embeds the whole directory with
`rust-embed` (`debug-embed`, so a debug build carries it too). Without a build it
warns and produces an API-only binary that answers 404 at `/`. Cargo never runs
npm: build the dashboard first, or let CI's `frontend-dist` artifact do it, as
`release.yml` and the `targets` matrix do.

## Design notes

- Queued ingest ([ADR 0002](docs/adr/0002-queued-ingest.md)). An upload only
  validates and stores the raw Report. One Report processor, elected with a
  Postgres advisory lock across replicas, turns Reports into Runs in upload
  order. Scoring depends on that order.
- PostgreSQL only ([ADR 0003](docs/adr/0003-postgres-only-async.md)).
- Repos and Projects ([ADR 0001](docs/adr/0001-repo-project-split.md)).
- Pushed CI jobs and attribution ([ADR 0004](docs/adr/0004-pushed-ci-jobs-and-attribution.md)).
- Retry attempts from JUnit ([ADR 0005](docs/adr/0005-retry-attempts-from-junit.md)).
- Rule-based Failure categories ([ADR 0006](docs/adr/0006-rule-based-failure-categories.md)).
- Daily Score history ([ADR 0007](docs/adr/0007-daily-score-history.md)).
- Issue links from other filers ([ADR 0008](docs/adr/0008-issue-links-from-other-filers.md)).
- Webhook Notifications ([ADR 0009](docs/adr/0009-webhook-notifications.md)).
- One Rust binary replaces the Python server
  ([ADR 0010](docs/adr/0010-rust-rewrite.md)).
- Every request needs a credential: a signed-in User or an API token
  ([Users, tokens and Scopes](docs/access.md)). Reads and the quarantine list
  take read access. Uploads and the Issue link endpoints (`PUT`/`DELETE
  …/issue`) take write access. The admin endpoints need a signed-in admin.
  MCP takes OAuth only. When you work on the auth code, keep the contract in
  mind. Never log a password, code, token or cookie, and never include one in
  Debug output, errors or audit entries.
- The UI marks each Execution status with a shape (filled circle, filled
  square, filled diamond, hollow circle) as well as a color. Green and red are
  hard to tell apart with deuteranopia, so color never carries meaning alone.
