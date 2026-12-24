// The one place the dashboard's API calls meet the telemetry module. The
// telemetry module itself is loaded with `import()` only when the server says
// dashboard telemetry is on; the hook stays in the main bundle and does nothing
// while no module is set, so calls before login state is known are not joined.
import type { Telemetry } from "./index";

let current: Telemetry | null = null;

/** Installs the running module, or removes it. */
export function setTelemetry(telemetry: Telemetry | null): void {
  current = telemetry;
}

/** The server's route templates, used as the record's route. */
export const ROUTES: ReadonlyArray<string> = [
  "/api/account/activity",
  "/api/account/mcp-clients",
  "/api/account/mcp-clients/{id}",
  "/api/account/password",
  "/api/account/sessions",
  "/api/account/sessions/{id}",
  "/api/account/totp/confirm",
  "/api/account/totp/disable",
  "/api/account/totp/start",
  "/api/admin/audit",
  "/api/admin/audit.csv",
  "/api/admin/audit/reads",
  "/api/admin/group-mappings",
  "/api/admin/group-mappings/preview",
  "/api/admin/repos",
  "/api/admin/repos/assignment",
  "/api/admin/tokens",
  "/api/admin/tokens/{id}",
  "/api/admin/tokens/{id}/revoke",
  "/api/admin/tokens/{id}/rotate",
  "/api/admin/trackers",
  "/api/admin/trackers/{id}",
  "/api/admin/trackers/{id}/credential",
  "/api/admin/trackers/{id}/disable",
  "/api/admin/trackers/{id}/enable",
  "/api/admin/trackers/{id}/test",
  "/api/admin/users",
  "/api/admin/users/{id}",
  "/api/admin/users/{id}/disable",
  "/api/admin/users/{id}/enable",
  "/api/admin/users/{id}/link",
  "/api/admin/users/{id}/password",
  "/api/admin/users/{id}/totp/reset",
  "/api/auth/captcha",
  "/api/auth/link",
  "/api/auth/login",
  "/api/auth/login/totp",
  "/api/auth/logout",
  "/api/auth/oidc/callback",
  "/api/auth/oidc/start",
  "/api/auth/state",
  "/api/ci-runs/{ci_run_id}/failures",
  "/api/jobs",
  "/api/jobs/summary",
  "/api/jobs/{job_id}/acknowledge",
  "/api/jobs/{job_id}/history",
  "/api/jobs/{job_id}/issue",
  "/api/oauth/authorize",
  "/api/quarantine",
  "/api/reports",
  "/api/reports/summary",
  "/api/reports/{report_id}",
  "/api/reports/{report_id}/retry",
  "/api/repos",
  "/api/repos/projects/{project}",
  "/api/summary",
  "/api/tests",
  "/api/tests/{test_id}/acknowledge",
  "/api/tests/{test_id}/history",
  "/api/tests/{test_id}/issue",
  "/api/tests/{test_id}/quarantine",
];

const MATCHERS = ROUTES.map((route) => {
  const source = route
    .split("/")
    .map((segment) =>
      /^\{[^}]+\}$/.test(segment) ? "[^/]+" : segment.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"),
    )
    .join("/");
  return { route, pattern: new RegExp(`^${source}$`) };
});

/** The known route template `url` names, or `"other"`. */
export function routeTemplate(url: string): string {
  const path = url.replace(/[?#].*$/s, "");
  const found = MATCHERS.find(({ pattern }) => pattern.test(path));
  return found ? found.route : "other";
}

/**
 * Performs one API call, joined to a trace when telemetry is on.
 *
 * `route` is the server's route template, never the concrete url. A telemetry
 * failure never changes the request: the fetch runs the same way without it.
 */
export async function tracedFetch(
  route: string,
  url: string,
  init?: RequestInit,
): Promise<Response> {
  let call: ReturnType<Telemetry["apiCall"]> | null = null;
  try {
    const method = (init?.method ?? "GET").toUpperCase();
    call = current?.apiCall(method, route) ?? null;
  } catch {
    // Telemetry never changes the request.
  }
  let nextInit = init;
  if (call) {
    try {
      const headers = new Headers(init?.headers);
      headers.set("traceparent", call.traceparent);
      nextInit = { ...init, headers };
    } catch {
      nextInit = init;
    }
  }
  try {
    const response =
      nextInit === undefined ? await globalThis.fetch(url) : await globalThis.fetch(url, nextInit);
    try {
      call?.done(response.status);
    } catch {
      // Ignore a telemetry failure.
    }
    return response;
  } catch (error: unknown) {
    try {
      call?.done(null);
    } catch {
      // Ignore a telemetry failure.
    }
    throw error;
  }
}
