---
status: accepted
---

# Issues go to Trackers, and a custom one is an HTTP service

FlakeRadar filed issues only on GitHub, with one token, in the Test's or Job's own
Repo. It now files through **Trackers** that admins set up in the web UI, and each
Repo uses one. GitHub, GitLab and Forgejo are built in. Any other system is a
plugin: an HTTP service that implements FlakeRadar's versioned contract. The rules
for when to file, comment, close and reopen exist once, outside the Trackers.

Status in 0.6: version 0.6 implements the GitHub, GitLab and Forgejo kinds. The
API refuses the plugin kind until a plugin implementation lands.

An **Issue link** stores its Tracker, its **Destination** and a stable ID beside the
key and URL, because Jira and Linear keys change when an issue moves. This amends
ADR 0008, where a link was a GitHub issue number in the Test's own Repo.

## Considered Options

- **WebAssembly modules for plugins:** rejected. Other people's code would run inside
  the server and hold the tracker credentials. In December 2026, Wasmtime still
  called its outbound HTTP support experimental.
- **An external command for plugins:** rejected. The command and its runtime would
  have to be in the server's container image.
- **Trackers in environment variables:** rejected. Several Trackers and a choice for
  each Repo do not fit them, and a change would need a restart.
- **Webhooks from Trackers:** not now. Every Tracker would have to reach FlakeRadar,
  and polling already works.

## Consequences

- The plugin contract is public. A breaking change needs a new major version.
- A plugin holds its tracker's credential, so FlakeRadar never sees it. Someone has
  to run one more service.
- FlakeRadar stores forge credentials, encrypted with the key that protects 2FA
  secrets.
- GitLab and Forgejo have no "not planned" close reason. A label says it there.
- A 404 clears an Issue link only when the token can still read issues in that
  Destination. Before, a token that lost access cleared good links.
- The `github_issue_*` fields leave the API and MCP with no transition period.
- Source links use the Repo's manual Forge first, then its Tracker when that is
  a Forge, then `https://github.com` when a Pipeline uses the `github` provider.
  A Repo with no known Forge has no source link.
- A Repo delete is `DELETE /api/repos?repo=`, and a Project delete is
  `DELETE /api/repos/projects/{project}?repo=`. A nested Repo name in a path
  segment would be ambiguous.
