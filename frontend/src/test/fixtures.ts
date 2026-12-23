// Typed row builders for the tests, one for a Tests row and one for a Jobs row
// (issue #299). A test names only the properties its assertions care about and
// lets the builder answer the rest with neutral values, so adding a field to the
// interface is one edit here instead of one per test file. The module imports
// from `../api` only, so any test or source file can import it.
import type { Issue, Job, TestCase } from "../api";

/** An Issue link with neutral values, plus the caller's overrides (ADR 0018). */
export function anIssue(overrides: Partial<Issue> = {}): Issue {
  return {
    tracker: "GitHub",
    tracker_kind: "github",
    key: "12",
    url: "https://github.com/acme/app/issues/12",
    state: "open",
    ...overrides,
  };
}

/** A Tests row with every property set to a neutral value, plus the caller's overrides. */
export function aTest(overrides: Partial<TestCase> = {}): TestCase {
  return {
    id: 0,
    repo: "",
    project: "",
    fingerprint: "",
    suite: "",
    classname: "",
    name: "",
    file: null,
    line: null,
    flakiness_score: 0,
    tier: "stable",
    confirmed_flake_count: 0,
    failure_category: null,
    clean_streak: 0,
    fail_streak: 0,
    broken: false,
    trend: null,
    last_status: "",
    last_seen_at: "",
    quarantined: false,
    quarantined_at: null,
    quarantine_reason: null,
    quarantine_expires_at: null,
    acknowledged_until: null,
    acknowledge_reason: null,
    issue: null,
    first_seen_at: "",
    new: false,
    impacted_runs: 0,
    impacted_branches: 0,
    time_lost_seconds: 0,
    ...overrides,
  };
}

/** A Jobs row with every property set to a neutral value, plus the caller's overrides. */
export function aJob(overrides: Partial<Job> = {}): Job {
  return {
    id: 0,
    repo: "",
    provider: "",
    pipeline: "",
    name: "",
    flakiness_score: 0,
    tier: "stable",
    confirmed_flake_count: 0,
    clean_streak: 0,
    trend: null,
    last_status: "",
    last_seen_at: "",
    summary: false,
    acknowledged_until: null,
    acknowledge_reason: null,
    issue: null,
    impacted_runs: 0,
    impacted_branches: 0,
    time_lost_seconds: 0,
    ...overrides,
  };
}
