## Agent skills

### Issue tracker

Issues are tracked in this repo's GitHub Issues. See `docs/agents/issue-tracker.md`.

### Domain docs

Single-context: `CONTEXT.md` at the repo root, plus `docs/adr/` for architecture decisions. See `docs/agents/domain.md`.

## Documentation site

A change that a user, an administrator or an API or MCP client can see MUST update the documentation site in the same PR. A PR without that update is not finished. Before you finish such a change, read `docs/agents/documentation-site.md`.

## Code standards

Rust code follows `docs/agents/code-standards-rust.md`, which records the lint set, the error type for each crate, and the testing rules. Before writing, reviewing or refactoring any Rust, load the `ms-rust` skill: its `SKILL.md` names the guideline files to read for the task at hand.

Some code has a formal proof or model. Before you change the Report queue, access, sign-in,
scoring, uploads or Issue filing, read `docs/formal-verification.md`.
