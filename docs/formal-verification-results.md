# What is proven

This page lists the rules that [formal verification](formal-verification.md)
covers, by area. It uses three words with one meaning each:

- **Proven (Kani)**: true for every input inside the stated bounds, under the
  stated assumptions.
- **Proven (Verus)**: true for the copy of the function, for inputs of any
  size, under the stated assumptions.
- **Checked (TLA+)**: true for every order of the modeled steps, for the small
  sizes in the configuration. It is not a proof.

Everything that is not on this page is not proven. The tests cover it.

## Tiers and flaky state

| Rule | Tool | Assumptions and bounds |
|---|---|---|
| A Test with a stored flaky state is flaky, never stable or suspect | Kani | Every score from 0 to 1 |
| Without a stored state, a score of zero is stable and a higher score is suspect | Kani | Every score from 0 to 1 |
| A new flaky state starts exactly at the Flake threshold. A stored start time is kept or cleared, never replaced | Kani | Every score, start time and `f64` threshold, including NaN |
| Between the Recover threshold and the Flake threshold, the stored state does not change. A Recover threshold above the Flake threshold cannot keep a Test flaky below the Flake threshold | Kani | As above |
| The stored state changes only when the score crosses a threshold | Verus | The score and the thresholds are integers, not `f64` |
| A Test is broken exactly when its Fail streak reaches a positive broken streak. Zero or less turns the rule off | Kani | Every `i64` pair |
| Clean streak and Fail streak count the newest passes or failures, and skip skipped Executions | Verus | A history of any length |

## Access

| Rule | Tool | Assumptions and bounds |
|---|---|---|
| A Caller with read access cannot write, and every Access level reads the Repos of its Scope | Kani | Every Caller kind and Access level. `Scope` is all Repos |
| A Caller that can write a Repo can read it | Kani | As above |
| Only a User with write access can make a change that is reserved for people | Kani | Every Caller kind and Access level |
| An admin session is exactly a User with admin access | Kani | Every Caller kind and Access level |
| The Scope of all Repos covers itself and the empty Scope, and contains `acme/app`. The empty Scope does not cover all Repos, and a User with write access and that Scope cannot read or write `acme/app` | Kani | These fixed values only |
| `Scope::covers` is reflexive and transitive, and a covering Scope contains every Repo of the covered one | Verus | Repo names are numbers. The Repo name rule and `BTreeSet::is_subset` are assumed |
| A change of access is classed as loss, no change, gain or other change by its Access level and Scope | Verus | `Scope` is a simple model |

Admin access is not limited to Users. The CLI and System Callers hold admin
access, and the `Caller` type also accepts an API token with it. These facts
limit what that means:

- The admin routes require an admin session, which only a User can have. Kani
  proves that rule about the `Caller` type. It does not prove that each admin
  route asks for it.
- The server refuses to create or change an API token with admin access. This
  is product code with tests, not a proof.

The TLA+ models check, for two or three concurrent requests:

- An authorization code and each refresh token work once, and a token family
  does not fork. After a User is disabled, nothing of the grant stays live.
- Reuse of an old or superseded refresh token ends the grant. Reuse of the
  latest spent token inside the grace window is refused, and the grant stays.
- Only the newest secret of an API token has no end time. A given end time
  never moves later, and an ended secret stays ended.
- No live session rests on an old password, a replaced two-factor secret or a
  removed identity, and a disabled User has no session. Turning two-factor
  authentication off keeps the sessions.
- Two admin changes at the same time cannot remove the last active local
  admin. Three can. See [known limits](#known-limits).

No model states that a revoked API token or a revoked access token is refused.
In a model that property cannot fail, because it repeats the condition of the
query.

## Scoring

| Rule | Tool | Assumptions and bounds |
|---|---|---|
| The flip rate is finite and from 0 to 1. Fewer than two Executions that were not skipped give zero | Kani | Three Executions, window of four, decay from 0 to 1, a contract for `powf` |
| The combined score is finite, from 0 to 1, and does not panic | Kani | As above, with two commit rows. `round4` and the Proven flake count are replaced |
| A Proven flake gives at least the Proven flake floor, and no count gives more than 1 | Kani | As above. The count is replaced: one for two fixed rows, or any value from 1 to 8 |
| With no Proven flake, an undefined flip rate scores zero. A flip rate of zero or more gives a score from 0 to 1 | Kani | `flip_score`, `round4` and the Proven flake count are replaced |
| `flip_score` returns zero for fewer than two entries or a window below two | Verus | A history of any length. The `f64` arithmetic is not proven |
| The Proven flake count is at most the number of Executions | Verus | A hash map stands for the ordered map |

The `powf` contract says that the newest weight is 1 and each other weight is
from 0 to 1. Kani does not prove it. No Kani harness uses more than three
Executions or a window smaller than the history.

The range rules do not hold for a negative decay: `combined_score` can then
panic. The server's range check for this setting accepts only 0 to 1. The
library functions are public and do not check the value.

## Settings ranges

| Rule | Tool | Assumptions and bounds |
|---|---|---|
| The fraction check accepts exactly the finite values from 0 to 1 | Kani | Every `f64`. The error text is not checked |
| The share check accepts exactly the finite values above 0 and at most 1 | Kani | As above |
| The wait check accepts exactly the finite values from 5e-10 to below 2^64 seconds, and returns a wait that is not zero | Kani | As above |

## Numbers and database arithmetic

| Rule | Tool | Assumptions and bounds |
|---|---|---|
| `Score::new` accepts exactly the finite values from 0 to 1 | Kani | Every `f64` |
| The window size and the batch limit never wrap or go negative | Kani | Every input value |
| A count of Executions adds to the counter of its status only | Kani | Every status |
| The lowercase hexadecimal check accepts exactly `0` to `9` and `a` to `f` | Kani | Every byte |
| A prune round is full exactly when one of its twelve counted tables reaches the batch size | Kani | Every count |
| Extreme retention settings do not overflow the cutoff date | Kani | Six day values and one fixed time |
| Database chunks are not empty and not larger than the limit. Borrowed chunk lengths add up to the input length. Owned chunks also hold only the input value | Kani | A set of fixed lengths, with identical items. Order is not checked |

## Uploads, paths and text

| Rule | Tool | Assumptions and bounds |
|---|---|---|
| In the multipart scanner, a part ends at the first boundary after it and never reads past the body | Verus | The byte search is assumed to follow its documentation. The setup of the boundary is not proven |
| Percent decoding gives the exact bytes and refuses text that is not UTF-8 | Verus | `String::from_utf8` is assumed to follow its documentation |
| A static file path with a backslash, a NUL byte or a `..` segment is refused | Verus | The byte form of the check, not the string operations |
| For a request target that starts with `/`: if the check allows the decoded target, a browser stays on this site | Verus | Targets without tab or line break bytes, which HTTP parsing rejects. The browser behavior is a model |
| The client address ignores the forwarded header from an untrusted peer | Verus | A model of the scan. The parsing of the header is not proven |
| Truncated text is exactly as specified, and fits a limit that can hold the marker | Verus | A list of characters stands for `String` |
| Page and limit arguments accept exactly their documented ranges, and the page offset cannot overflow | Kani | Every `i64` |
| A hexadecimal digit converts exactly for `0` to `9`, `a` to `f` and `A` to `F` | Kani | Every byte |
| While a password change is required, the API, MCP and metrics paths are refused and the sign-in and asset paths stay open | Kani | Paths of 9 and 12 bytes, made from 15 different characters |
| An IPv4 address is public outside the 15 refused blocks. An IPv6 address is public inside `2000::/3` and outside the four refused blocks | Kani | Every IPv4 and IPv6 address |
| The Tracker answer policy matches its documented table, and only an unreachable Tracker ends a batch as unreachable | Kani | Every row and column |
| The telemetry allow list search agrees with a full search | Kani | One constant sorted list of four entries, ASCII keys of at most eight bytes |

The path check accepts an absolute path such as `/etc`. No file outside the
dashboard files is read, because the file lookup is a fixed table.

## Sign-in

The TLA+ models check:

- A time-based code step, a recovery code and a login ticket each sign in once,
  and the number of attempts has a limit.
- A login link signs in once, and a withdrawn link does not sign in.
- A provider login state is used once, and one person never owns two Users.
- Two overlapping provider logins leave the User with the Repo Scope of the
  latest logged-in groups.

Kani proves that the TOTP check refuses every time before 1970, for one fixed
secret and one code that is valid at time zero. Kani does not prove the accepted
time window or the database rule that a step is used once. It does not prove
password hashing or the identity provider exchange.

## Report queue

The TLA+ model checks, for two servers and a few Reports:

- With no faults, at most one server holds a claimed Report.
- No Report is counted twice, and no accepted Report is lost, without manual
  retry or dismiss.
- Each pending Report ends as processed or failed. This assumes that faults
  stop, that server calls return and that no other database session holds the
  processor lock.

A second model checks the in-memory queue of the Tracker task. Every batch is
queued, held, finished or recorded as dropped. A full queue drops its oldest
batch. No wake-up is lost, and a stopped task holds nothing that it has not
started to file. Each batch ends as finished or dropped only if the server
takes the processor lock again and the Tracker list becomes readable.

## Issue filing

The TLA+ model checks:

- With no faults, one filer, no links by people and no closes, a Test has at
  most one open Issue.
- With one filer, no links by people and no closes, two open filer Issues for
  one Test mean that a create was not recorded.
- A plugin Tracker that honors the key creates at most one open Issue per Test,
  despite up to three faults. This needs one filer, no links by people or
  closes, and the key stored first.
- A state sync clears only a closed Issue, and filing does not overwrite a live
  link.
- Each Test gets a link if the forge answers. This needs one filer that keeps
  running, no closes, and later Reports that include each unlinked Test again.

## Weekly digest

The TLA+ model checks that two servers post each time slot at most once. A
claimed slot is not always posted: an empty digest sends nothing, and a crash
after the claim loses that digest.

## Known limits

TLA+ configurations named `finding-*` expect a violation: they model what the
code does today. A `window-*` configuration expects a gap that the design
accepts. Nothing here changes the product code.

| Configuration | Effect |
|---|---|
| `ReportQueue.finding-two-processors` | If only the lock connection of the processor drops, two servers can hold Report claims at the same time |
| `ReportQueue.finding-retry-race` | Retry requests that overlap on one failed JUnit Report can process it twice and count its Executions twice |
| `ReportQueue.finding-dismiss-race` | A dismiss that overlaps a retry can delete the Report that the retry queued |
| `Filing.finding-batch-window` | A link that a person adds while a batch files can leave an extra open Issue ([ADR 0008](adr/0008-issue-links-from-other-filers.md)) |
| `Filing.finding-two-leaders`, `-keyed`, `-without-loss` | Two processors can file the same Test twice, with or without an idempotency key |
| `Filing.finding-filer-stalls` | A Test that the filer did not reach stays without an Issue until a later Report includes it |
| `BatchQueue.finding-stop-mid-batch` | A server stop during filing leaves the rest of the batch unfiled |
| `BatchQueue.finding-standby-never-leads` | Batches that a standby server holds wait until it takes the processor lock |
| `BatchQueue.finding-registry-unreadable` | While the Tracker list cannot be read, batches wait |
| `ProviderLogin.finding-link-race-error` | A login through a link can answer a server error when the same identity signs in for the first time at that moment. A retry works |
| `LastAdmin.finding-stale-target`, `finding-three-transactions` | An unlikely overlap of three admin changes can leave no active local admin. `flakeradar admin create` on the server makes a new one |
| `Filing.window-crash` | A crash or a lost response after the forge creates an Issue gives a duplicate on a Tracker without idempotency keys |
| `Filing.window-human-link` | A link that a person adds during one create call leaves both Issues open |
| `Digest.finding-empty-digest` | A slot with an empty digest stays claimed and sends nothing. The code intends this |
| `Digest.window-crash-after-claim` | A crash after the claim skips that digest |

## What is not proven

| Subject | Why |
|---|---|
| Floating point arithmetic (`powf`, rounding) | Verus treats `f64` comparisons as unknown. Kani assumes a contract for `powf`, and did not finish with the real rounding, even on fixed values |
| Most string and map code, named Repo sets in a Scope | Kani did not finish within the time and memory limits. Verus supports only part of the standard library |
| HTTP header handling and the login throttle | The Kani compiler fails, or the run exceeds the memory limit |
| The retry delay of the Report processor, captcha expiry | The Kani compiler crashed on the harness |
| Retention cutoff and TOTP failure window for every date | Kani did not finish |
| The TOTP time window | It is inside a library, which the harness does not reach |
| Regular expressions | The Kani compiler fails on the Repo name pattern, so harnesses replace that function |
| Group mapping evaluation | The Kani harness did not finish. Verus covers only the classification of the result |
| SQL and database behavior | No tool here reads SQL. The models describe locks and commits by hand |
| HTTP, async code and `unsafe` code in dependencies | Outside the reach of these harnesses |
| The dashboard | Not part of this work |
| Anything the models leave out | Each module header lists it, for example expiry times, rate limits and clock drift |
