# FlakeRadar

FlakeRadar is a self-hosted service that finds flaky tests and flaky CI jobs.
It is for teams that run tests in CI and re-run failed jobs without knowing
which tests are unreliable. It reads JUnit XML reports, records each result with
its commit, and gives each test a flakiness score.

![The FlakeRadar tests leaderboard](docs/images/tests-leaderboard.png)

## Where to start

You use FlakeRadar to fix flaky tests
: Read [how FlakeRadar works](docs/concepts.md). Then
  [send test results from CI](docs/ci-integration.md), or
  [connect your agent](docs/mcp.md).

You run a FlakeRadar server
: [Deploy it](docs/deployment.md), then [create Users and API
  tokens](docs/access.md). You can also [connect an identity provider](docs/oidc/index.md)
  for sign-in and map provider groups to access. When something fails, start
  at the [runbooks](docs/runbooks/index.md).

You write an API client
: Read the [API guide](docs/api.md) and the [reference](reference/index.md).

The source code and the releases are on
[GitHub](https://github.com/andrewthetechie/flakeradar).

```{toctree}
:caption: User docs
:hidden:

docs/concepts
docs/ci-integration
docs/mcp
docs/api
Glossary <glossary>
```

```{toctree}
:caption: Administrator docs
:hidden:

docs/deployment
docs/configuration
docs/access
docs/access-reference
docs/oidc/index
docs/oidc/keycloak
docs/oidc/authentik
docs/oidc/google
docs/oidc/entra-id
docs/oidc/okta
docs/trackers
docs/github-issues
docs/forgejo-issues
docs/gitlab-issues
docs/notifications
docs/monitoring
docs/telemetry
docs/upgrading-to-0.5
docs/upgrading-to-0.6
```

```{toctree}
:caption: Tracker plugins
:hidden:

docs/tracker-plugins
docs/tracker-plugin-guide
docs/tracker-plugin-jira-linear
```

```{toctree}
:caption: Runbooks
:hidden:

docs/runbooks/index
docs/runbooks/server-does-not-start
docs/runbooks/queue-stuck
docs/runbooks/failed-reports
docs/runbooks/backup-restore
docs/runbooks/leaked-token
docs/runbooks/leaked-link
docs/runbooks/nobody-can-sign-in-through-the-provider
docs/runbooks/encryption-key
docs/runbooks/issues-not-filed
docs/runbooks/webhooks-not-delivered
```

```{toctree}
:caption: Contributor docs
:hidden:

docs/formal-verification
docs/formal-verification-results
```

```{toctree}
:caption: Reference
:hidden:

reference/index
```
