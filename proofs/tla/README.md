# TLA+ models of the concurrent protocols

Each module models one protocol as the code runs it, and names the function and
file behind each action. The header of each module lists what it leaves out. TLC
checks every state reachable inside the small constants of each file in `cfg/`.
That is not a proof for more servers, Reports or requests.

| Module | Protocol |
|---|---|
| `ReportQueue` | Report processor: advisory lock, claim, commit, retry, manual writes |
| `OAuth`, `ApiToken` | Codes, refresh rotation, revocation, disable, token rotation |
| `SignIn`, `LoginLink` | Second login step and the single-use login link |
| `Filing` | Issue filing, idempotency keys, link sync |
| `BatchQueue` | The in-memory queue of the Tracker task |
| `ProviderLogin`, `MappedAccess` | Concurrent provider logins, and the access a login writes |
| `Sessions` | Session creation against disable, password and 2FA changes |
| `LastAdmin` | The "one active local admin remains" guard |
| `Digest` | The weekly digest claim |

## Run

```sh
TLA2TOOLS_JAR=/path/to/tla2tools.jar JAVA=/path/to/java ./check.sh [name filter]
```

The script downloads nothing. It runs four configurations side by side; set
`LANES`, `TLC_WORKERS` or `TLC_HEAP` to change that. It runs on tla2tools
v1.7.4 and v1.8.0 with the same answers (the v1.8.0 asset is rebuilt under its
tag, so the pin is the v1.7.4 checksum; the GitHub release of v1.7.4 lists no
asset digest, so the size above is the second check). It was run with:

| Tool | Release | SHA-256 |
|---|---|---|
| `tla2tools.jar` | tlaplus `v1.7.4` (2,274,532 bytes) | `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88` |
| Temurin JRE | `jdk-21.0.13.1+2`, linux x64 | `18f44fab9065217f3ba61d0eef8a7b5f3c3713aa7293001b0d4ac10ede3850f0` |

## Configurations

The first line of each `cfg/` file says what TLC must answer. The script fails
when the answer differs.

- `*.safety`, `*.liveness` and other `pass` files: the properties hold.
- `*.broken-*`: one guard is removed, and TLC must find the violation.
- `*.finding-*` and `*.window-*`: the code as written, or an accepted gap, breaks
  the property. A fixed finding has a plain-name `pass` configuration and keeps
  its old case as a `*.broken-*` file.
  `ReportQueue.manual-guarded` and `Filing.recheck-closes-batch-window` model a
  possible fix that the code does not have.

The `ReportQueue` session advisory lock alone no longer carries
`OneProcessor`: a processing transaction holds the transaction processing lock
from the claim through commit. The session lock stays because it elects the
leader that starts and stops the leader tasks. `ReportQueue.broken-no-advisory-lock`
and `ReportQueue.broken-no-row-lock` were removed because neither removal makes
a modeled property fail while the processing lock is on;
`ReportQueue.broken-no-processing-lock` fails `OneProcessor`, and the
`broken-no-load-lock-*` pair fail the manual-write properties.

When you change one of the modeled functions, change its action too. Nothing
checks that the models still match the code.

## What the liveness rows assume

Every property has a `broken-*` or `finding-*` file in which it fails. A
property that cannot fail is not checked and not listed.

The liveness properties hold under the assumptions each module header names.
Two are not given by the code: a standby's Tracker task runs again only when
its process takes the processor lock (`BatchQueue.finding-standby-never-leads`),
and an unreadable Tracker registry retries forever
(`BatchQueue.finding-registry-unreadable`).
