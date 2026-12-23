# FlakeRadar

Self-hosted flaky-test and flaky-job detection: CI uploads JUnit reports and CI job results, and FlakeRadar scores how often each Test's or Job's outcome flips between pass and fail.

## Language

### Where tests live

**Repo**:
A source repository, identified by its lowercase path of two or more parts (for example `andrewthetechie/writers-app`, or `group/subgroup/app` on GitLab). Unique across the instance.
_Avoid_: Repository slug, project (for a repository)

**Project**:
A named test suite inside a Repo, such as `frontend`, `backend` or `e2e`. Unique within its Repo, and the same name can exist in other Repos. A Repo with a single suite uses the project `default`.
_Avoid_: Suite (that is a JUnit concept), component, package

**Test**:
One logical test case, identified by its suite, classname and name within one Repo and Project. It is the same Test across runs, branches and CI providers.
_Avoid_: Test case (in user-facing text), spec

**Project root**:
The directory of a Project inside its Repo, such as `frontend`. File paths that a Project reports are relative to it.

**Pipeline**:
A named CI workflow in a Repo, such as the GitHub Actions workflow `.github/workflows/ci.yml`. It groups Jobs and is not scored itself.
_Avoid_: Workflow (in provider-neutral text), build

**Job**:
One job within a Pipeline, identified by its name within its Pipeline. Each matrix leg is its own Job, such as `test (ubuntu, 3.12)`. A Job belongs to a Repo, not to a Project, because one Job can run several Projects' tests.
_Avoid_: Check, step, Run (that is a processed Report)

**CI run**:
One run of a Pipeline in the CI provider, identified by its CI run ID within a Repo. Its Jobs upload Reports, so one CI run can produce many Runs and Job executions.
_Avoid_: Run (that is a processed Report), build, workflow run (in provider-neutral text)

**CI run attempt**:
One try of a CI run, numbered from 1. A re-run of the CI run is a new attempt with the same CI run ID. A Report that gives no attempt number counts as attempt 1.
_Avoid_: Attempt (alone: an Execution's attempt is a retry inside one Run, numbered from 0), retry

**Location**:
The file (relative to the Project root) and line where a Test is defined, as the latest report gave them. A Location is not part of a Test's identity, and many runners report none.

### What CI reports

**Report**:
One upload from CI, of one of two kinds. A JUnit report is one JUnit XML file for a Repo and Project, and it becomes a Run. A Pipeline report is the Job results of one attempt of one Pipeline run, and it becomes Job executions. A Report is pending until it is processed. Then it has either been processed, or it has failed and is kept with its error.
_Avoid_: Upload, payload

**Run**:
The processed result of one Report: the Executions for one Repo and Project at a specific commit SHA.
_Avoid_: Build, Job (that is a CI job)

**Suspected infrastructure**:
A Run whose mass failure is left out of scoring: it holds at least `INFRA_MIN_TESTS` distinct Tests, and at least `INFRA_FAIL_SHARE` of them failed or errored on their last attempt. Its Executions stay stored, counted and listed, but feed neither the Flakiness score, nor the Proven flake count, nor either streak. Each Run is judged alone, never a whole CI run across its Runs.
_Avoid_: Flaky run, bad run, infra failure (that names the guessed cause, not the mark)

**Execution**:
One try of a Test by the test runner, and its outcome (passed, failed, error or skipped), within one Run. The outcome is what that try did: a retry that passed is passed, even when a runner setting reports the Test as failed because it needed a retry. When the test runner retries a Test inside the same Run, each retry is its own Execution, numbered from 0 in the order they ran. A CI re-run is not a retry: it produces a new Run.
_Avoid_: Result

**Job execution**:
One Job's outcome (passed, failed or skipped) in one attempt at a specific commit SHA. A re-run of the same CI run is a new attempt and a new Job execution. A cancelled Job counts as skipped.
_Avoid_: Job run, build

**Failure message**:
The short, one-line reason that a failing Execution gives, such as `AssertionError: expected 3, got 4`.

**Failure category**:
The likely cause of a failing Execution: timing, network, environment, assertion or other. Rules assign it from the Failure message and Failure details. A Test's Failure category is the most common one among its recent failing Executions.
_Avoid_: Root cause (the category is a guess, not a diagnosis)

**Failure details**:
The full output that a failing Execution gives: the traceback and any captured stdout or stderr.
_Avoid_: Stack trace (details can hold more than a trace)

### How flakiness is judged

**Flakiness score**:
A number from 0 to 1 that measures how often a Test's or Job's outcome flips between pass and fail, with recent flips weighted more. A Test that always fails scores 0: it is broken, not flaky. Flips count only on the Repo's Default branch. On other branches, only Proven flakes count, because a fail then a pass on a new commit there is usually a fix, not a flake.

**Default branch**:
The Repo's main line of development, such as `main`, as CI last reported it. Until it is known, every branch counts as the Default branch.

**Proven flake**:
A commit SHA on which the same Test or Job both passed and failed. This proves nondeterminism and puts a floor under the Flakiness score.
_Avoid_: Confirmed flake, same-SHA flip (in user-facing text)

**Explained failure**:
A failed Job execution in which at least one Test execution uploaded by that same Job attempt also failed, or a failed **Summary Job** with another failed non-summary Job in the same CI run attempt. The failing Tests or Job explain it, so it does not count against the Job's Flakiness score.

**Unexplained failure**:
A failed Job execution with no failing Test execution from the same Job attempt and, for a Summary Job, no failed non-summary Job in the same CI run attempt: a failure from setup, infrastructure or a step outside the test runner. Only these count against a Job's Flakiness score.

**Summary Job**:
A Job that runs no Tests and only reports whether the Jobs it `needs` succeeded (the alls-green pattern). A reporter marks it with `summary: true`. Its failure is explained by another failed non-summary Job in the same CI run attempt, and an explained failure is never scored. A failure with no such Job (its own step broke) is unexplained and counts against it.
_Avoid_: Gate job, aggregator job

**Score history**:
A Test's or Job's Flakiness score and Proven flake count at the end of each day, with that day's counts of Executions and failures. It shows whether a Test or Job is getting worse or better.

**Clean streak**:
The number of non-skipped Executions of a Test or Job on the Default branch since its last failure. After a fix, a growing Clean streak shows that the fix held.

**Flake threshold**:
The Flakiness score at or above which a Test or Job becomes flaky.

**Recover threshold**:
The Flakiness score below which a flaky Test or Job's `flaky_since` clears and it
stops being flaky. It is lower than the Flake threshold by design, and must not
exceed it: the band between the two is what keeps a score that hovers at the Flake
threshold from moving a Test in and out of the flaky tier on every Report.

**Flaky test**:
A Test whose `flaky_since` is set: it reached the Flake threshold, which set the
instant, and its score has not yet fallen below the Recover threshold, which would
clear it. The state is stored on the row by the rescore, and every tier the server
computes reads it rather than the score.

**New test**:
A Test first seen within `NEW_TEST_DAYS` days: `first_seen_at` stores when the
Report first mentioned it, and it is reported as `new` while that instant is
within the window. It is about being recently added, not about flakiness, so a
New test can be Stable and `GET /api/tests?new=true` still lists it. Unlike
**New flaky test**, it needs no Flake threshold, and the window applies to Tests
only, not to Jobs.

**New flaky test**:
A Flaky test (or Job) that became flaky within the last N days: its Flakiness score is at or above the Flake threshold now, and N days ago it was below the threshold — or it has no Score history that old. The leaderboard's `new=7` toggle and the `new_within_days` API and MCP argument list them. Unlike **New test**, which is about being recently added, it must be flaky.

**Suspect test**:
A Test that is neither Flaky nor Stable: its Flakiness score is above 0 and its
`flaky_since` is NULL. The score bound stays, but the state qualifies it — a score
at or above the Flake threshold with no stored `flaky_since` reads as Suspect,
because the tier follows the state and not the score alone.

**Stable test**:
A Test whose Flakiness score is 0.

**Broken test**:
A Test that fails on the Repo's Default branch `broken_streak`
consecutive runs in a row. It scores 0 like a Stable test, but it is broken,
not flaky: it has not fixed itself. `broken` is a separate flag, set when a
Test's **Fail streak** reaches the threshold on the Default branch.

**Fail streak**:
The number of consecutive non-skipped failing Executions of a Test on the
Default branch, newest first — the reverse of its **Clean streak**. A pass (or
an unknown Default branch counting every branch) resets it to 0.

**Quarantine**:
A reversible human decision that marks a Test as one whose failures a team tolerates, in one of two modes the workflow picks: the test runner may skip it (the skip list at `GET /api/quarantine`), or it runs the Test and the summary action gates the job on it (`gate: true`). What is stored stays one boolean, so the person decides that a Test is quarantined and the workflow decides how it is honoured. The person who quarantines can record a reason and set an expiry; when the expiry passes, maintenance (the prune step) clears the quarantine — still a human decision, because a person set the expiry. FlakeRadar never quarantines a Test on its own, and agents cannot quarantine through the MCP server.

**Acknowledge**:
A reversible human decision, for 1 to 30 days with an optional reason, that a
Test or Job is known and owned. It ends at its date (the prune step clears it)
or when a person clears it. Unlike **Quarantine** it never lets the test runner
skip a Test, and it applies to Jobs too. While it lasts, FlakeRadar sends no
**Notification** and files no issue for the Test or Job.

_Avoid_: Snooze, mute, ignore.

### How changes are announced

**Tier change**:
A move of a Test or Job's `flaky_since` as a rescore detected it: from NULL to set
(`test.flaky` / `job.flaky`) or from set to NULL (`test.recovered` /
`job.recovered`). A score that drifts between the Flake threshold and the Recover
threshold moves nothing, and a move between Stable and Suspect is not one either,
because it crosses no state. See [ADR 0012](docs/adr/0012-tier-hysteresis.md).

**Notification**:
A message sent to every configured Webhook URL: a Test or Job that became flaky,
one that left the flaky tier, or a Test whose **Fail streak** just reached the
broken threshold on the Default branch (`test.broken`). A Test that is now broken
has not recovered, so leaving the flaky tier sends it no `test.recovered`; a Test
that stops being broken sends nothing, and its later fix sends a Notification only
if the score crosses the threshold again. A Report that changes the Default branch
sends none, and neither does a retention prune. A Notification is best effort:
FlakeRadar keeps no record of it, so one that is not delivered is lost.
_Avoid_: Alert, webhook (that is the transport, not the message)

**Event**:
A record of one change and its cause. A Test or Job became flaky or stopped being
flaky, a Test became broken or stopped being broken, or a Repo or Project was deleted.
Some Events have no **Notification**, such as those from a Report that changed the
Default branch, a retention prune, or an acknowledged Test or Job.
_Avoid_: Message, alert, Notification (that is news for people, and leaves some changes out)

**Event stream**:
All Events of the instance in the order they were recorded, kept for a limited time.
A Caller reads only the Events in its Scope. A reader can receive the same Event twice.
_Avoid_: Feed, queue, topic (that is a broker's word)

**Cursor**:
A reader's place in the Event stream. The reader keeps it, and FlakeRadar does not.
_Avoid_: Offset, page

**Connector**:
A separate program that reads the Event stream and passes each Event to one message
broker, such as RabbitMQ.
_Avoid_: Plugin (that connects a system that holds issues), integration

**Webhook URL**:
An endpoint that receives Notifications, set in `FLAKERADAR_WEBHOOK_URLS`. It is
a credential, because a Slack hook URL contains its own token, so logs name only
its host.

### Tracking work

**Tracker**:
One configured connection to a system that holds issues, with its own address and credential. An instance can have several of the same kind, and each **Repo** uses at most one.
_Avoid_: Issue tracker integration, provider (that is the CI provider), backend

**Tracker kind**:
The type of system a **Tracker** connects to: GitHub, GitLab, Forgejo or plugin.

**Forge**:
A system that hosts source code: GitHub, GitLab or Forgejo. Each is also a **Tracker kind**, but a plugin is not a Forge.
_Avoid_: Git host, provider

**Destination**:
The place in a **Tracker** where a **Repo**'s issues go, such as `acme/triage` or the Jira project `QA`. On a **Forge**, it is the Repo itself unless an admin chose another.
_Avoid_: Project (that is a test suite), target

**Issue link**:
The issue that tracks a flaky **Test** or **Job**, on one **Tracker** and in one **Destination**. FlakeRadar sets it when it files an issue, and any other filer (a bot, an agent or a person) can set or clear it. While it lasts, FlakeRadar files no other issue for that Test or Job. It ends when the issue is closed as completed or is gone, but not when the issue is **Declined**.
_Avoid_: Ticket, bug (for the issue)

**Declined**:
The state of an issue that the team closed because it accepts the flake. Its **Issue link** stays, so FlakeRadar files nothing new until someone reopens the issue or removes the link.
_Avoid_: Not planned, won't fix (each is one Tracker's wording)

### Who may do what

**User**:
A person with a FlakeRadar login, created by an admin, or at first login when the Group mapping allows it.
_Avoid_: Account, member

**Identity provider**:
The organization's OIDC service that vouches for a person.
_Avoid_: IdP, SSO provider

**Local User**:
A User who logs in with a FlakeRadar password.
_Avoid_: Password user

**Federated User**:
A User who logs in only through the Identity provider.
_Avoid_: SSO user, provider user

**Group mapping**:
The rules that turn a Federated User's groups at the Identity provider into an Access level and a Scope. While at least one rule exists, the Group mapping alone sets those values for Federated Users.
_Avoid_: Role mapping

**API token**:
A credential for a machine, such as a CI system. It is not owned by a User: it records who created it, and it outlives that User. An admin reviews the tokens a departing person created.
_Avoid_: API key, shared token, secret

**Caller**:
Whoever made a request: a User or an API token.
_Avoid_: Actor, principal, client

**Access level**:
What a Caller may do inside its Scope: read, or write, which includes read. A User can also be an admin, who manages Users, API tokens, Trackers and Repo Tracker assignment, reads the Audit log and always has a Scope of all Repos. An API token is never an admin.
_Avoid_: Role, permission

**Scope**:
The Repos a Caller can see and act on: all Repos, or a list of them. A Repo is in a Scope as a whole, never one Project of it. A Repo outside the Scope does not exist for that Caller.
_Avoid_: Permission, grant

**Audit log**:
The record of what Callers did: each write, login, failed login, refused request and change to a User or API token, and a daily count of reads per Caller, Repo and action.
_Avoid_: Access log (that is the server's request log), history
