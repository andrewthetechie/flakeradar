// The `ui` project: the built dashboard served statically with every /api/*
// call answered by page.route from fixtures in e2e/fixtures/. It exercises the
// states a real server rarely produces — empty lists, a failing read, a refused
// write, a pending queue, a long name, a null category and trend, and the
// pagination boundary.
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, type Page } from "@playwright/test";
import { defaultAuthState, mockApi } from "./mockApi";
import { readFixture } from "./fixtures";
import { test } from "./sharedFixture";

const emptyTestsPage = { items: [], total: 0, page: 1, page_size: 50 };
const emptyJobsPage = { items: [], total: 0, page: 1, page_size: 50 };
const zeroSummary = {
  total_tests: 0,
  flaky_tests: 0,
  suspect_tests: 0,
  confirmed_flaky_tests: 0,
  new_flaky_7d: 0,
  total_runs: 0,
  executions_30d: 0,
  failures_30d: 0,
  flake_threshold: 0.5,
  category_counts: { network: 0, environment: 0, timing: 0, assertion: 0, other: 0 },
};
const zeroJobSummary = {
  total_jobs: 0,
  flaky_jobs: 0,
  suspect_jobs: 0,
  confirmed_flaky_jobs: 0,
  new_flaky_7d: 0,
  job_executions_30d: 0,
  job_failures_30d: 0,
  flake_threshold: 0.5,
  pipelines: [],
};

test.describe("ui: mocked API states", () => {
  test("empty lists: no repos, no tests, no jobs render their empty states", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/repos$/, method: "GET", body: [] },
      { match: /^\/api\/summary$/, body: zeroSummary },
      { match: /^\/api\/tests$/, body: emptyTestsPage },
      { match: /^\/api\/reports\/summary$/, body: { pending: 0, failed: 0 } },
      { match: /^\/api\/jobs\/summary$/, body: zeroJobSummary },
      { match: /^\/api\/jobs$/, body: emptyJobsPage },
    ]);
    await page.goto("/");
    await expect(page.getByText("No flaky or suspect tests in this view.")).toBeVisible();
    // The scope picker has the "All repos" option and nothing else, and the
    // Project picker stays disabled while no Repo is chosen.
    const repoPicker = page.getByLabel("Repo");
    await expect(repoPicker.locator("option")).toHaveCount(1);
    await expect(repoPicker).toHaveValue("");
    await expect(page.getByLabel("Project")).toBeDisabled();
    // The tiles say zero, and the queue indicator is absent on an empty queue.
    await expect(page.getByTestId("stat-tile")).toHaveCount(8);
    await expect(page.getByTestId("stat-tile").first()).toContainText("0");
    await expect(page.getByRole("button", { name: /pending · \d+ failed/ })).toHaveCount(0);

    await page.goto("/?view=jobs");
    await expect(page.getByText("No flaky or suspect jobs in this view.")).toBeVisible();
    await expect(page.getByTestId("stat-tile")).toHaveCount(7);
    mocks.assertNoUnmocked();
  });

  test("issue links on a Test row and a Job row show the key, the target and the state", async ({
    page,
    apiFailures,
  }) => {
    type Rows = { items: Record<string, unknown>[] };
    const tests = readFixture<Rows>("tests");
    tests.items[1].issue = {
      tracker: "GitHub",
      tracker_kind: "github",
      key: "34",
      url: "https://github.com/demo/shop/issues/34",
      state: "declined",
    };
    const jobs = readFixture<Rows>("jobs");
    jobs.items[0].issue = {
      tracker: "Triage",
      tracker_kind: "plugin",
      key: "OPS-7",
      url: "https://jira.example/browse/OPS-7",
      state: "moved",
    };
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      { match: /^\/api\/tests$/, body: tests },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
      { match: /^\/api\/jobs\/summary$/, body: readFixture("jobsSummary") },
      { match: /^\/api\/jobs$/, body: jobs },
    ]);

    await page.goto("/");
    const testRow = page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" });
    const testLink = testRow.getByRole("link", { name: "#34 (declined)", exact: true });
    await expect(testLink).toHaveAttribute("href", "https://github.com/demo/shop/issues/34");

    await page.goto("/?view=jobs");
    const jobLink = page.getByRole("row").getByRole("link", { name: "OPS-7 (moved)", exact: true });
    await expect(jobLink).toHaveAttribute("href", "https://jira.example/browse/OPS-7");
    mocks.assertNoUnmocked();
  });

  test("a 500 on every read shows the error banner", async ({ page, apiFailures }) => {
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/repos$/, method: "GET", status: 500 },
      { match: /^\/api\/summary$/, status: 500 },
      { match: /^\/api\/tests$/, status: 500 },
      { match: /^\/api\/reports\/summary$/, status: 500 },
    ]);
    await page.goto("/");
    const banner = page.getByRole("alert");
    await expect(banner).toContainText("Could not reach the FlakeRadar API");
    // One of the reads the view makes is named, with its status, as `api.ts`
    // words it. Which one reaches the banner first is the loader's own race.
    await expect(banner).toContainText(/\/api\/(repos|summary|tests|reports\/summary) -> 500/);
    // Nothing was rendered as if it were data.
    await expect(page.getByTestId("stat-tile")).toHaveCount(0);
    mocks.assertNoUnmocked();
  });

  test("a 422 on a quarantine write shows the error banner and sends no second change", async ({
    page,
    apiFailures,
  }) => {
    let quarantineCalls = 0;
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      { match: /^\/api\/tests$/, body: readFixture("tests") },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
      {
        match: /^\/api\/tests\/\d+\/quarantine$/,
        status: 422,
        body: { detail: "expires_in_days beyond 365" },
        onCall: () => {
          quarantineCalls++;
        },
      },
    ]);
    await page.goto("/?repo=demo/shop");
    const row = page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" });
    await row.getByRole("button", { name: "Quarantine" }).click();
    // The dialog asks for the reason and the expiry before anything is sent.
    const dialog = page.getByRole("dialog", { name: /Quarantine test_payment_gateway_timeout/ });
    await expect(dialog).toBeVisible();
    await expect(dialog.getByLabel(/Reason/)).toBeVisible();
    await expect(dialog.getByRole("radio", { name: "30 days" })).toBeVisible();
    expect(quarantineCalls).toBe(0);
    await dialog.getByRole("button", { name: "Confirm" }).click();
    await expect(page.getByRole("alert")).toContainText("quarantine 2 -> 422");
    // One write only: a refused change is not retried.
    await expect.poll(() => quarantineCalls).toBe(1);
    mocks.assertNoUnmocked();
  });

  test("a pending queue shows the indicator and lists the failed reports", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      { match: /^\/api\/tests$/, body: readFixture("tests") },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummaryPending") },
      { match: /^\/api\/reports$/, body: readFixture("reportsFailed") },
    ]);
    await page.goto("/");
    const indicator = page.getByRole("button", { name: "3 pending · 1 failed" });
    await expect(indicator).toBeVisible();
    await indicator.click();
    const panel = page.getByRole("region", { name: "Failed reports" });
    await expect(panel.getByText("parse failed: unexpected token")).toBeVisible();
    await expect(panel.getByText("#42 · demo/shop / backend · abcdef1234")).toBeVisible();
    mocks.assertNoUnmocked();
  });

  test("a long name, a null category and a null trend render, and page 2 reaches the boundary", async ({
    page,
    apiFailures,
  }) => {
    const longName =
      "test_checkout_total_rounding_with_a_payment_gateway_that_clamps_to_two_decimals_and_then_rounds_bankers_half_even_on_a_decimal_edge_case_so_the_total_stays_at_104_85";
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      {
        match: /^\/api\/tests$/,
        bodyFn: (url) =>
          url.searchParams.get("page") === "2" ? readFixture("testsPage2") : readFixture("tests"),
      },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
    ]);
    await page.goto("/?repo=demo/shop");
    // The long, separator-free name is present and wrapped rather than clipped.
    const longRow = page.getByRole("row").filter({ hasText: longName });
    await expect(longRow).toBeVisible();
    // Its null `failure_category` shows no likely-cause badge and its null
    // `trend` shows no trend mark; the tier label still shows.
    await expect(longRow).not.toContainText("likely:");
    await expect(longRow.getByTitle(/versus 14 days ago/)).toHaveCount(0);
    await expect(longRow).toContainText("flaky");
    // A row that does carry both shows them, so the two assertions above are not
    // vacuous.
    const timedRow = page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" });
    await expect(timedRow).toContainText("likely: timing");
    await expect(timedRow.getByTitle(/Worsening/)).toHaveCount(1);

    // Pagination boundary: 60 Tests at 50 per page is two pages.
    const pages = page.getByRole("navigation", { name: "Leaderboard pages" });
    await expect(pages).toContainText("Page 1 of 2 · 1–50 of 60");
    await expect(pages.getByRole("button", { name: "‹ Prev" })).toBeDisabled();
    await pages.getByRole("button", { name: "Next ›" }).click();
    await expect(
      page.getByRole("row").filter({ hasText: "test_a_brand_new_flaky_case_on_the_second_page" }),
    ).toBeVisible();
    await expect(pages).toContainText("Page 2 of 2 · 51–60 of 60");
    await expect(pages.getByRole("button", { name: "Next ›" })).toBeDisabled();
    mocks.assertNoUnmocked();
  });

  test("a phone-width window hides Impact with Proof, and 641px brings both back", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/repos$/, method: "GET", body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      { match: /^\/api\/tests$/, body: readFixture("tests") },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
    ]);
    await page.goto("/?repo=demo/shop");
    const proof = page.getByRole("columnheader", { name: "Proof" });
    const impact = page.getByRole("columnheader", { name: "Impact" });
    await expect(proof).toBeVisible();
    await expect(impact).toBeVisible();
    // The phone rule is `max-width: 640px`, so 640 is already narrow — a breakpoint
    // that only bites below 40rem would leave Impact up while Proof is gone.
    await page.setViewportSize({ width: 640, height: 800 });
    await expect(proof).toBeHidden();
    await expect(impact).toBeHidden();
    await page.setViewportSize({ width: 641, height: 800 });
    await expect(proof).toBeVisible();
    await expect(impact).toBeVisible();
    mocks.assertNoUnmocked();
  });
});

// Screenshots of the Tracker pages and every dialog, written to the repo's
// target/ui-shots/ when the `ui` project runs.
const SHOTS = fileURLToPath(new URL("../../target/ui-shots", import.meta.url));
mkdirSync(SHOTS, { recursive: true });
async function shot(page: Page, name: string) {
  await page.screenshot({ path: join(SHOTS, `${name}.png`), fullPage: true });
}

function trackerFixture(overrides: Record<string, unknown> = {}) {
  return {
    id: 1,
    name: "github.com",
    kind: "github",
    address: "https://github.com",
    issue_label: "flakeradar",
    declined_label: "wontfix",
    default_destination: "acme/triage",
    enabled: true,
    is_default: true,
    has_credential: true,
    link_count: 3,
    assigned_repos: 2,
    credential_state: "ready",
    last_success_at: "2026-07-21T09:00:00Z",
    last_error_at: null,
    last_error: null,
    ...overrides,
  };
}

function assignmentFixture(repo: string, overrides: Record<string, unknown> = {}) {
  return {
    repo,
    use_default_tracker: true,
    tracker_id: null,
    tracker_name: null,
    effective_tracker_id: 1,
    effective_tracker_name: "main GitHub",
    effective_tracker_kind: "github",
    destination: null,
    effective_destination: repo,
    forge_kind: null,
    forge_address: null,
    upload_forge_kind: null,
    upload_forge_address: null,
    effective_forge_source: null,
    effective_forge_kind: null,
    effective_forge_address: null,
    ...overrides,
  };
}

test.describe("ui: Tracker pages", () => {
  test("trackers: health list, create, edit, credential, test, disable and delete dialogs", async ({
    page,
    apiFailures,
  }) => {
    let savedCredentialTests = 0;
    const trackers = [
      trackerFixture(),
      trackerFixture({
        id: 2,
        name: "old GitLab",
        kind: "gitlab",
        address: "https://gitlab.example/group",
        enabled: false,
        is_default: false,
        has_credential: false,
        link_count: 0,
        credential_state: "none",
        last_success_at: null,
        last_error_at: "2026-07-20T08:00:00Z",
        last_error: "HTTP 401 Unauthorized",
      }),
      trackerFixture({
        id: 3,
        name: "broken",
        is_default: false,
        credential_state: "unreadable",
        last_success_at: null,
        last_error_at: "2026-07-19T08:00:00Z",
        last_error: "the stored credential cannot be decrypted",
      }),
    ];
    const assignments = [
      assignmentFixture("acme/app", { tracker_id: 1, effective_tracker_id: 1 }),
      assignmentFixture("demo/shop", { tracker_id: 1, effective_tracker_id: 1 }),
    ];
    let createdBody: unknown = null;
    let credentialBody: unknown = null;
    let patchedBody: unknown = null;
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/admin\/trackers$/,
        method: "GET",
        bodyFn: () => ({ items: trackers, total: trackers.length }),
      },
      {
        match: /^\/api\/admin\/repos$/,
        method: "GET",
        bodyFn: () => ({ items: assignments, total: assignments.length }),
      },
      {
        match: /^\/api\/admin\/trackers$/,
        method: "POST",
        status: 201,
        onCall: (req) => {
          createdBody = req.postDataJSON();
          const body = createdBody as Record<string, unknown>;
          trackers.push(
            trackerFixture({
              id: 9,
              name: String(body.name),
              kind: body.kind,
              address: String(body.address),
              issue_label: String(body.issue_label),
              declined_label: String(body.declined_label),
              default_destination: body.default_destination,
              is_default: body.is_default,
              has_credential: false,
              link_count: 0,
              last_success_at: null,
            }),
          );
        },
        bodyFn: () => trackers.find((t) => t.id === 9),
      },
      {
        match: /^\/api\/admin\/trackers\/1$/,
        method: "PATCH",
        onCall: (req) => {
          patchedBody = req.postDataJSON();
        },
        bodyFn: () => trackers[0],
      },
      {
        match: /^\/api\/admin\/trackers\/9\/credential$/,
        method: "PUT",
        onCall: (req) => {
          credentialBody = req.postDataJSON();
          trackers[3]!.has_credential = true;
        },
        bodyFn: () => trackers[3],
      },
      {
        match: /^\/api\/admin\/trackers\/9\/test$/,
        method: "POST",
        onCall: () => {
          savedCredentialTests += 1;
        },
        body: { ok: true, detail: "Signed in as team-bot" },
      },
      {
        match: /^\/api\/admin\/trackers\/1\/test$/,
        method: "POST",
        body: { ok: true, detail: "Signed in as ada" },
        onCall: () => {
          trackers[0]!.last_error = null;
          trackers[0]!.last_error_at = null;
        },
      },
      {
        match: /^\/api\/admin\/trackers\/1\/disable$/,
        method: "POST",
        onCall: () => {
          trackers[0]!.enabled = false;
        },
        bodyFn: () => trackers[0],
      },
      {
        match: /^\/api\/admin\/trackers\/1\/enable$/,
        method: "POST",
        onCall: () => {
          trackers[0]!.enabled = true;
        },
        bodyFn: () => trackers[0],
      },
      {
        match: /^\/api\/admin\/trackers\/1$/,
        method: "DELETE",
        status: 204,
        onCall: () => {
          trackers.splice(0, 1);
        },
      },
    ]);

    await page.goto("/admin/trackers");
    await expect(page.getByRole("heading", { name: "Trackers", exact: true })).toBeVisible();
    await expect(page.getByText("No credential is stored.")).toBeVisible();
    await expect(
      page.getByText(
        "The stored credential cannot be decrypted. Set the key that sealed it, or enter a new credential.",
      ),
    ).toBeVisible();
    await expect(page.getByText("Last error: HTTP 401 Unauthorized")).toBeVisible();
    await shot(page, "trackers-page");

    // Phone width: the list and its buttons remain inside the viewport.
    await page.setViewportSize({ width: 360, height: 780 });
    await expect(page.getByRole("heading", { name: "Trackers", exact: true })).toBeVisible();
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1),
    ).toBe(true);
    await shot(page, "trackers-phone");
    await page.setViewportSize({ width: 1280, height: 720 });

    // Edit: the credential warning before saving, and the dialog shot.
    const firstRow = page.getByRole("listitem").filter({ hasText: "github.com" }).first();
    await firstRow.getByRole("button", { name: "Edit github.com" }).click();
    const editDialog = page.getByRole("dialog", { name: "Edit github.com" });
    await expect(
      editDialog.getByText(
        "Changing the address or the kind removes the credential. Enter it again.",
      ),
    ).toBeVisible();
    await editDialog.getByLabel("Address").fill("https://github.example");
    await expect(editDialog.getByRole("alert")).toContainText(
      "Changing the address or the kind removes the credential.",
    );
    await expect(
      editDialog.getByText(
        "Existing links are checked on the new address next; ones not found there are cleared.",
      ),
    ).toBeVisible();
    await shot(page, "tracker-edit-dialog");
    await editDialog.getByRole("button", { name: "Cancel" }).click();

    // Create dialog with the shared form.
    await page.getByRole("button", { name: "Create Tracker" }).click();
    const createDialog = page.getByRole("dialog", { name: "Create Tracker" });
    await shot(page, "tracker-create-dialog");
    await expect(createDialog.getByLabel("Default Tracker")).not.toBeChecked();
    await createDialog.getByLabel("Name").fill("team GitHub");
    await createDialog.getByLabel("Address").fill("https://github.example");
    await createDialog.getByLabel("Default Destination").fill("acme/triage");
    await createDialog.getByRole("button", { name: "Create Tracker" }).click();
    await expect(page.getByText("team GitHub")).toBeVisible();
    expect(createdBody).toMatchObject({
      name: "team GitHub",
      kind: "github",
      address: "https://github.example",
      issue_label: "flakeradar",
      declined_label: "wontfix",
      default_destination: "acme/triage",
      enabled: true,
      is_default: false,
    });

    // Set credential: screenshot, save, field is empty again and never shown.
    const newRow = page.getByRole("listitem").filter({ hasText: "team GitHub" }).first();
    await newRow.getByRole("button", { name: "Set credential for team GitHub" }).click();
    const credentialDialog = page.getByRole("dialog", { name: "Set credential for team GitHub" });
    const credentialInput = credentialDialog.getByLabel("Credential");
    await expect(credentialInput).toHaveValue("");
    await expect(credentialInput).toHaveAttribute("data-1p-ignore", "true");
    await expect(credentialInput).toHaveAttribute("data-bwignore", "true");
    await shot(page, "tracker-credential-dialog");
    await credentialDialog.getByLabel("Credential").fill("ghp_ui_secret_value");
    await credentialDialog.getByRole("button", { name: "Save credential" }).click();
    await expect(credentialDialog).toHaveCount(0);
    expect(credentialBody).toEqual({ credential: "ghp_ui_secret_value" });
    // A saved credential is tested at once.
    await expect(page.getByRole("status")).toContainText("Signed in as team-bot");
    expect(savedCredentialTests).toBe(1);
    await expect(page.locator("body")).not.toContainText("ghp_ui_secret_value");
    await newRow.getByRole("button", { name: "Replace credential for team GitHub" }).click();
    const replaceDialog = page.getByRole("dialog", {
      name: "Replace credential for team GitHub",
    });
    await expect(replaceDialog.getByLabel("Credential")).toHaveValue("");
    await replaceDialog.getByLabel("Credential").fill("ghp_replacement_value");
    await replaceDialog.getByRole("button", { name: "Save credential" }).click();
    await expect(replaceDialog).toHaveCount(0);
    await expect.poll(() => savedCredentialTests).toBe(2);

    // Test connection writes its readable result.
    await firstRow.getByRole("button", { name: "Test connection to github.com" }).click();
    await expect(page.getByRole("status")).toContainText("Signed in as ada");
    await shot(page, "tracker-test-result");

    // Disable and enable.
    await firstRow.getByRole("button", { name: "Disable github.com" }).click();
    await expect(firstRow).toContainText("disabled");
    await firstRow.getByRole("button", { name: "Enable github.com" }).click();
    await expect(firstRow).toContainText("enabled");

    // Delete confirmation shows both counts before deleting.
    await firstRow.getByRole("button", { name: "Delete github.com" }).click();
    const deleteDialog = page.getByRole("dialog", { name: "Delete github.com" });
    await expect(deleteDialog).toContainText("3 live Issue links");
    await expect(deleteDialog).toContainText("2 assigned Repos");
    await expect(deleteDialog).toContainText("This is the default Tracker.");
    const deleteConfirm = deleteDialog.getByRole("button", { name: "Delete Tracker" });
    await expect(deleteConfirm).toBeDisabled();
    await deleteDialog.getByLabel("Type github.com to confirm").fill("github.com");
    await shot(page, "tracker-delete-dialog");
    await deleteConfirm.click();
    await expect(deleteDialog).toHaveCount(0);
    await expect(page.getByText("github.com", { exact: true })).toHaveCount(0);
    expect(patchedBody).toBeNull();
    mocks.assertNoUnmocked();
  });

  test("trackers: choose GitLab and keep its default address", async ({ page, apiFailures }) => {
    const trackers: Array<Record<string, unknown>> = [];
    let createdBody: unknown = null;
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/admin\/trackers$/,
        method: "GET",
        bodyFn: () => ({ items: trackers, total: trackers.length }),
      },
      {
        match: /^\/api\/admin\/trackers$/,
        method: "POST",
        status: 201,
        onCall: (req) => {
          createdBody = req.postDataJSON();
          const body = createdBody as Record<string, unknown>;
          trackers.push(
            trackerFixture({
              id: 1,
              name: String(body.name),
              kind: body.kind,
              address: String(body.address),
              is_default: body.is_default,
              has_credential: false,
              credential_state: "none",
            }),
          );
        },
        bodyFn: () => trackers[0],
      },
    ]);
    await page.goto("/admin/trackers");
    await page.getByRole("button", { name: "Create Tracker" }).click();
    const dialog = page.getByRole("dialog", { name: "Create Tracker" });
    await dialog.getByLabel("Kind").selectOption("gitlab");
    await expect(dialog.getByLabel("Address")).toHaveValue("https://gitlab.com");
    await dialog.getByLabel("Name").fill("gitlab.com");
    await dialog.getByRole("button", { name: "Create Tracker" }).click();
    await expect(page.getByText("gitlab.com", { exact: true })).toBeVisible();
    expect(createdBody).toMatchObject({
      name: "gitlab.com",
      kind: "gitlab",
      address: "https://gitlab.com",
    });
    mocks.assertNoUnmocked();
  });

  test("trackers: the empty list explains how to begin after an upgrade", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/admin\/trackers$/, method: "GET", body: { items: [], total: 0 } },
    ]);
    await page.goto("/admin/trackers");
    await expect(page.getByText(/No Trackers yet/)).toBeVisible();
    await expect(page.getByText(/FLAKERADAR_ENCRYPTION_KEY/)).toBeVisible();
    await expect(page.getByText(/set its credential to your GitHub token/)).toBeVisible();
    await expect(page.getByText(/Your first Tracker becomes the default Tracker/)).toBeVisible();
    await shot(page, "trackers-empty");
    mocks.assertNoUnmocked();
  });

  test("trackers: no default notice and choosing one", async ({ page, apiFailures }) => {
    const trackers = [
      trackerFixture({ id: 1, name: "one", is_default: false, assigned_repos: 0 }),
      trackerFixture({ id: 2, name: "two", is_default: false, assigned_repos: 0 }),
    ];
    let patched: unknown = null;
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/admin\/trackers$/,
        method: "GET",
        bodyFn: () => ({ items: trackers, total: trackers.length }),
      },
      {
        match: /^\/api\/admin\/trackers\/2$/,
        method: "PATCH",
        onCall: (req) => {
          patched = req.postDataJSON();
          trackers[0]!.is_default = false;
          trackers[1]!.is_default = true;
        },
        bodyFn: () => trackers[1],
      },
    ]);
    await page.goto("/admin/trackers");
    await expect(
      page.getByText("No default Tracker. Repos that use the default file no issues."),
    ).toBeVisible();
    await shot(page, "trackers-no-default");
    await page.getByRole("button", { name: "Choose default Tracker" }).click();
    const dialog = page.getByRole("dialog", { name: "Choose default Tracker" });
    await shot(page, "tracker-default-dialog");
    await dialog.getByLabel("Tracker").selectOption("2");
    await dialog.getByRole("button", { name: "Make default" }).click();
    await expect(dialog).toHaveCount(0);
    expect(patched).toEqual({ is_default: true });
    await expect(page.getByText(/No default Tracker/)).toHaveCount(0);
    mocks.assertNoUnmocked();
  });

  test("create dialog starts as the default when no default exists", async ({
    page,
    apiFailures,
  }) => {
    const mocks = mockApi(page, apiFailures, [
      { match: /^\/api\/admin\/trackers$/, method: "GET", body: { items: [], total: 0 } },
    ]);
    await page.goto("/admin/trackers");
    await page.getByRole("button", { name: "Create Tracker" }).click();
    const dialog = page.getByRole("dialog", { name: "Create Tracker" });
    await expect(dialog.getByLabel("Default Tracker")).toBeChecked();
    await expect(dialog.getByLabel("Kind").locator("option")).toHaveText([
      "GitHub",
      "GitLab",
      "Forgejo",
      "plugin",
    ]);
    mocks.assertNoUnmocked();
  });

  test("repos: no default hint when Trackers exist but none is default", async ({
    page,
    apiFailures,
  }) => {
    const trackers = [
      trackerFixture({ name: "main GitHub", is_default: false, assigned_repos: 0 }),
    ];
    const assignments = [
      assignmentFixture("acme/app", {
        use_default_tracker: true,
        effective_tracker_id: null,
        effective_tracker_name: null,
        effective_tracker_kind: null,
        effective_destination: null,
      }),
    ];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/repos$/,
        method: "GET",
        body: [{ name: "acme/app", projects: [{ name: "web", root: "web" }] }],
      },
      {
        match: /^\/api\/admin\/trackers$/,
        bodyFn: () => ({ items: trackers, total: trackers.length }),
      },
      {
        match: /^\/api\/admin\/repos$/,
        method: "GET",
        bodyFn: () => ({ items: assignments, total: assignments.length }),
      },
    ]);
    await page.goto("/admin/repos");
    await expect(
      page.getByText("No default Tracker. Repos that use the default file no issues."),
    ).toBeVisible();
    await expect(
      page.getByText("No Tracker resolves for this Repo, so nothing is filed."),
    ).toBeVisible();
    await shot(page, "repos-no-default");
    mocks.assertNoUnmocked();
  });

  test("repos: Tracker and Destination assignments, plugin notice and validation error", async ({
    page,
    apiFailures,
  }) => {
    const trackers = [
      trackerFixture({ name: "main GitHub", default_destination: null, link_count: 0 }),
      trackerFixture({
        id: 2,
        name: "Jira plugin",
        kind: "plugin",
        address: "https://jira.example",
        is_default: false,
        default_destination: null,
        link_count: 0,
      }),
      trackerFixture({
        id: 3,
        name: "team GitLab",
        kind: "gitlab",
        address: "https://gitlab.example",
        is_default: false,
        default_destination: "group/default",
        link_count: 0,
      }),
    ];
    const assignments = [
      assignmentFixture("acme/app"),
      assignmentFixture("acme/plugin", {
        use_default_tracker: false,
        tracker_id: 2,
        tracker_name: "Jira plugin",
        effective_tracker_id: 2,
        effective_tracker_name: "Jira plugin",
        effective_tracker_kind: "plugin",
        destination: null,
        effective_destination: null,
      }),
      assignmentFixture("demo/shop", {
        use_default_tracker: false,
        tracker_id: null,
        tracker_name: null,
        effective_tracker_id: null,
        effective_tracker_name: null,
        effective_tracker_kind: null,
        effective_destination: null,
      }),
      assignmentFixture("acme/upload", {
        upload_forge_kind: "gitlab",
        upload_forge_address: "https://gitlab.example",
        effective_forge_source: "upload",
        effective_forge_kind: "gitlab",
        effective_forge_address: "https://gitlab.example",
      }),
    ];
    let lastPut: unknown = null;
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/repos$/,
        method: "GET",
        body: [
          { name: "acme/app", projects: [{ name: "web", root: "web" }] },
          { name: "acme/plugin", projects: [{ name: "default", root: "." }] },
          { name: "demo/shop", projects: [{ name: "default", root: "." }] },
          { name: "acme/upload", projects: [{ name: "default", root: "." }] },
        ],
      },
      {
        match: /^\/api\/admin\/trackers$/,
        bodyFn: () => ({ items: trackers, total: trackers.length }),
      },
      {
        match: /^\/api\/admin\/repos$/,
        method: "GET",
        bodyFn: () => ({ items: assignments, total: assignments.length }),
      },
      {
        match: /^\/api\/admin\/repos\/assignment$/,
        method: "PUT",
        onCall: (req) => {
          const body = req.postDataJSON() as {
            use_default_tracker: boolean;
            tracker_id: number | null;
            destination: string | null;
            forge_kind: "github" | "gitlab" | "forgejo" | null;
            forge_address: string | null;
            clear_upload_forge: boolean;
          };
          lastPut = body;
          const repo = new URL(req.url()).searchParams.get("repo")!;
          const tracker = body.use_default_tracker
            ? trackers.find((t) => t.is_default)!
            : body.tracker_id == null
              ? null
              : trackers.find((t) => t.id === body.tracker_id)!;
          const assignment = assignments.find((a) => a.repo === repo)!;
          assignment.use_default_tracker = body.use_default_tracker;
          assignment.tracker_id = body.use_default_tracker ? null : body.tracker_id;
          assignment.tracker_name =
            !body.use_default_tracker && body.tracker_id != null ? tracker!.name : null;
          assignment.effective_tracker_id = tracker?.id ?? null;
          assignment.effective_tracker_name = tracker?.name ?? null;
          assignment.effective_tracker_kind = tracker?.kind ?? null;
          assignment.destination = body.destination;
          assignment.effective_destination =
            tracker == null
              ? null
              : (body.destination ??
                (tracker.default_destination as string | null) ??
                (tracker.kind === "plugin" ? null : repo));
          assignment.forge_kind = body.forge_kind;
          assignment.forge_address = body.forge_address;
          if (body.clear_upload_forge) {
            assignment.upload_forge_kind = null;
            assignment.upload_forge_address = null;
          }
          const trackerForge = tracker && tracker.kind !== "plugin";
          assignment.effective_forge_kind = body.forge_kind ?? (trackerForge ? tracker.kind : null);
          assignment.effective_forge_address =
            body.forge_address ??
            (trackerForge ? tracker.address : assignment.upload_forge_address);
          assignment.effective_forge_source =
            body.forge_kind != null
              ? "manual"
              : trackerForge
                ? "tracker"
                : assignment.upload_forge_address != null
                  ? "upload"
                  : null;
        },
        bodyFn: (url) =>
          assignments.find((a) => a.repo === url.searchParams.get("repo")) ?? assignments[0],
      },
    ]);
    await page.goto("/admin/repos");
    await expect(page.getByRole("heading", { name: "Repos", exact: true })).toBeVisible();
    await expect(page.getByText(/This plugin Tracker needs a Destination/)).toBeVisible();
    await expect(page.getByText("No Tracker resolves for this Repo")).toBeVisible();
    await expect(page.getByText("Jira plugin (plugin)")).toBeVisible();
    await shot(page, "repos-page");

    const appRow = page.getByRole("listitem").filter({ hasText: "acme/app" }).first();
    await appRow.getByRole("button", { name: "Edit assignment for acme/app" }).click();
    const dialog = page.getByRole("dialog", { name: "Edit assignment for acme/app" });
    await shot(page, "repo-assignment-dialog");
    await dialog.getByLabel("Tracker").selectOption("tracker:2");
    await expect(dialog.getByText(/This plugin Tracker needs a Destination/)).toBeVisible();
    await dialog.getByRole("button", { name: "Save assignment" }).click();
    await expect(dialog.getByRole("alert")).toContainText(
      "This plugin Tracker needs a Destination for this Repo.",
    );
    expect(lastPut).toBeNull();
    await dialog.getByLabel("Destination override").fill("QA");
    await dialog.getByRole("button", { name: "Save assignment" }).click();
    await expect(dialog).toHaveCount(0);
    expect(lastPut).toEqual({
      use_default_tracker: false,
      tracker_id: 2,
      destination: "QA",
      forge_kind: null,
      forge_address: null,
      clear_upload_forge: false,
    });
    await expect(appRow).toContainText("Jira plugin (plugin)");
    await expect(appRow).toContainText("QA");

    // A manual Forge is set on the Repo, and Automatic clears it again.
    await appRow.getByRole("button", { name: "Edit assignment for acme/app" }).click();
    const forgeDialog = page.getByRole("dialog", { name: "Edit assignment for acme/app" });
    await expect(forgeDialog.getByLabel("Source forge")).toHaveValue("automatic");
    await forgeDialog.getByLabel("Source forge").selectOption("gitlab");
    await forgeDialog.getByLabel("Forge address").fill("https://gitlab.example");
    await forgeDialog.getByRole("button", { name: "Save assignment" }).click();
    await expect(forgeDialog).toHaveCount(0);
    expect(lastPut).toEqual({
      use_default_tracker: false,
      tracker_id: 2,
      destination: "QA",
      forge_kind: "gitlab",
      forge_address: "https://gitlab.example",
      clear_upload_forge: false,
    });
    await expect(appRow).toContainText("Open on GitLab at https://gitlab.example");
    await appRow.getByRole("button", { name: "Edit assignment for acme/app" }).click();
    const clearDialog = page.getByRole("dialog", { name: "Edit assignment for acme/app" });
    await expect(clearDialog.getByLabel("Source forge")).toHaveValue("gitlab");
    await clearDialog.getByLabel("Source forge").selectOption("automatic");
    await clearDialog.getByRole("button", { name: "Save assignment" }).click();
    await expect(clearDialog).toHaveCount(0);
    expect(lastPut).toEqual({
      use_default_tracker: false,
      tracker_id: 2,
      destination: "QA",
      forge_kind: null,
      forge_address: null,
      clear_upload_forge: false,
    });

    // The upload Forge can be cleared, and the next upload sets it again.
    const uploadRow = page.getByRole("listitem").filter({ hasText: "acme/upload" }).first();
    await expect(uploadRow).toContainText("GitLab at https://gitlab.example");
    await uploadRow.getByRole("button", { name: "Edit assignment for acme/upload" }).click();
    const uploadDialog = page.getByRole("dialog", { name: "Edit assignment for acme/upload" });
    await expect(
      uploadDialog.getByText("The next JUnit upload that names a Forge sets it again."),
    ).toBeVisible();
    await uploadDialog.getByRole("button", { name: "Clear upload Forge" }).click();
    await uploadDialog.getByRole("button", { name: "Save assignment" }).click();
    await expect(uploadDialog).toHaveCount(0);
    expect(lastPut).toEqual({
      use_default_tracker: true,
      tracker_id: null,
      destination: null,
      forge_kind: null,
      forge_address: null,
      clear_upload_forge: true,
    });
    await expect(uploadRow).toContainText("Upload Forge");
    await expect(uploadRow).not.toContainText("GitLab at https://gitlab.example");

    // Phone width: the Repo list and the assignment dialog fit.
    await page.setViewportSize({ width: 360, height: 780 });
    await expect(page.getByRole("heading", { name: "Repos", exact: true })).toBeVisible();
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1),
    ).toBe(true);
    const pluginRow = page.getByRole("listitem").filter({ hasText: "acme/plugin" }).first();
    await pluginRow.getByRole("button", { name: "Edit assignment for acme/plugin" }).click();
    const phoneDialog = page.getByRole("dialog", { name: "Edit assignment for acme/plugin" });
    await expect(phoneDialog).toBeVisible();
    await shot(page, "repo-assignment-dialog-phone");
    await phoneDialog.getByRole("button", { name: "Cancel" }).click();
    mocks.assertNoUnmocked();
  });

  test("telemetry endpoint failure leaves the dashboard working", async ({ page, apiFailures }) => {
    const bodies: string[] = [];
    const traced: string[] = [];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: { ...defaultAuthState, telemetry: true },
      },
      { match: /^\/api\/repos$/, body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      {
        match: /^\/api\/tests$/,
        body: readFixture("tests"),
        onCall: (request) => {
          const parent = request.headers()["traceparent"];
          if (parent) traced.push(parent);
        },
      },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
      {
        match: /^\/api\/telemetry\/browser$/,
        method: "POST",
        status: 500,
        onCall: (request) => {
          bodies.push(request.postData() ?? "");
        },
      },
    ]);
    await page.goto("/");
    await expect(
      page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" }),
    ).toBeVisible();
    // A signed-in read after the module loaded carries traceparent, so the
    // module is running before the page hides.
    await page.getByLabel("Search").fill("checkout");
    await expect.poll(() => traced.length).toBeGreaterThan(0);
    await page.evaluate(() => {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => "hidden",
      });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect.poll(() => bodies.length).toBe(1);
    const batch = JSON.parse(bodies[0]) as { v: number; records: Array<{ type?: string }> };
    expect(batch.v).toBe(1);
    expect(batch.records.length).toBeGreaterThan(0);
    // The refused endpoint changed nothing the page does next.
    await page.getByLabel("Search").fill("payment");
    await expect(
      page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" }),
    ).toBeVisible();
    mocks.assertNoUnmocked();
  });

  test("a thrown error arrives without its message", async ({ page, apiFailures }) => {
    const marker = "SECRET-BROWSER-MESSAGE-433";
    const bodies: string[] = [];
    const traced: string[] = [];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: { ...defaultAuthState, telemetry: true },
      },
      { match: /^\/api\/repos$/, body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      {
        match: /^\/api\/tests$/,
        body: readFixture("tests"),
        onCall: (request) => {
          const parent = request.headers()["traceparent"];
          if (parent) traced.push(parent);
        },
      },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
      {
        match: /^\/api\/telemetry\/browser$/,
        method: "POST",
        onCall: (request) => {
          bodies.push(request.postData() ?? "");
        },
      },
    ]);
    await page.goto("/");
    await expect(
      page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" }),
    ).toBeVisible();
    await page.getByLabel("Search").fill("checkout");
    await expect.poll(() => traced.length).toBeGreaterThan(0);
    const script = await page.evaluate(() => {
      const source =
        document.querySelector('script[type="module"]')?.getAttribute("src") ??
        "/assets/missing.js";
      return new URL(source, location.href).pathname;
    });
    await page.evaluate(
      ({ marker, script }) => {
        window.dispatchEvent(
          new ErrorEvent("error", {
            error: new TypeError(marker),
            message: marker,
            filename: `${location.origin}${script}`,
            lineno: 12,
            colno: 34,
          }),
        );
      },
      { marker, script },
    );
    await page.evaluate(() => {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => "hidden",
      });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect.poll(() => bodies.length).toBe(1);
    expect(bodies[0]).not.toContain(marker);
    const batch = JSON.parse(bodies[0]) as {
      records: Array<Record<string, unknown>>;
    };
    const error = batch.records.find((record) => record.type === "error");
    expect(error).toMatchObject({
      type: "error",
      error_type: "TypeError",
      script,
      line: 12,
      column: 34,
    });
    expect(error).not.toHaveProperty("message");
    mocks.assertNoUnmocked();
  });

  test("telemetry off sends no batch and no traceparent", async ({ page, apiFailures }) => {
    const bodies: string[] = [];
    const traced: string[] = [];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: { ...defaultAuthState, telemetry: false },
      },
      { match: /^\/api\/repos$/, body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      {
        match: /^\/api\/tests$/,
        body: readFixture("tests"),
        onCall: (request) => {
          const parent = request.headers()["traceparent"];
          if (parent) traced.push(parent);
        },
      },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
      {
        match: /^\/api\/telemetry\/browser$/,
        method: "POST",
        onCall: (request) => {
          bodies.push(request.postData() ?? "");
        },
      },
    ]);
    await page.goto("/");
    await expect(
      page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" }),
    ).toBeVisible();
    await page.waitForTimeout(500);
    await page.evaluate(() => {
      window.dispatchEvent(new ErrorEvent("error", { message: "SECRET-OFF-433" }));
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => "hidden",
      });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await page.waitForTimeout(300);
    await page.getByLabel("Search").fill("checkout");
    expect(traced).toEqual([]);
    expect(bodies).toEqual([]);
    mocks.assertNoUnmocked();
  });

  test("log out drops the queued records and sends nothing for 11 seconds", async ({
    page,
    apiFailures,
  }) => {
    let signedOut = false;
    const bodies: string[] = [];
    const traced: string[] = [];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        bodyFn: () => ({
          ...defaultAuthState,
          user: signedOut ? null : defaultAuthState.user,
          telemetry: true,
        }),
      },
      {
        match: /^\/api\/auth\/logout$/,
        method: "POST",
        status: 204,
        onCall: () => {
          signedOut = true;
        },
      },
      { match: /^\/api\/repos$/, body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      {
        match: /^\/api\/tests$/,
        body: readFixture("tests"),
        onCall: (request) => {
          const parent = request.headers()["traceparent"];
          if (parent) traced.push(parent);
        },
      },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
      {
        match: /^\/api\/telemetry\/browser$/,
        method: "POST",
        onCall: (request) => {
          bodies.push(request.postData() ?? "");
        },
      },
    ]);
    await page.goto("/");
    await expect(
      page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" }),
    ).toBeVisible();
    await page.getByLabel("Search").fill("checkout");
    await expect.poll(() => traced.length).toBeGreaterThan(0);
    await page.getByRole("button", { name: /ada/ }).click();
    await page.getByRole("menuitem", { name: "Log out" }).click();
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    await page.waitForTimeout(11_000);
    expect(bodies).toEqual([]);
    mocks.assertNoUnmocked();
  });

  test("an expired session stops telemetry on the login page", async ({ page, apiFailures }) => {
    let expired = false;
    const bodies: string[] = [];
    const traced: string[] = [];
    const mocks = mockApi(page, apiFailures, [
      {
        match: /^\/api\/auth\/state$/,
        body: { ...defaultAuthState, telemetry: true },
      },
      { match: /^\/api\/repos$/, body: readFixture("repos") },
      { match: /^\/api\/summary$/, body: readFixture("summary") },
      {
        match: /^\/api\/tests$/,
        statusFn: () => (expired ? 401 : 200),
        body: readFixture("tests"),
        onCall: (request) => {
          const parent = request.headers()["traceparent"];
          if (parent) traced.push(parent);
        },
      },
      { match: /^\/api\/reports\/summary$/, body: readFixture("reportsSummary") },
      {
        match: /^\/api\/telemetry\/browser$/,
        method: "POST",
        statusFn: () => (expired ? 401 : 204),
        onCall: (request) => {
          bodies.push(request.postData() ?? "");
        },
      },
    ]);
    await page.goto("/");
    await expect(
      page.getByRole("row").filter({ hasText: "test_payment_gateway_timeout" }),
    ).toBeVisible();
    await page.getByLabel("Search").fill("checkout");
    await expect.poll(() => traced.length).toBeGreaterThan(0);
    expired = true;
    await page.getByLabel("Search").fill("payment");
    await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
    await expect(page).toHaveURL(/\/login/);
    await page.waitForTimeout(11_000);
    expect(bodies).toEqual([]);
    mocks.assertNoUnmocked();
  });
});
