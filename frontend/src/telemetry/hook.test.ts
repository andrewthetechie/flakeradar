// The fetch wrapper: route templates, the traceparent header, and doing nothing
// while telemetry is off.
import { afterEach, describe, expect, it, vi } from "vitest";
import openapiRaw from "../../openapi.json?raw";
import { ROUTES, routeTemplate, setTelemetry, tracedFetch } from "./hook";
import type { Telemetry } from "./index";

afterEach(() => {
  setTelemetry(null);
  vi.unstubAllGlobals();
});

/** Paths in the OpenAPI document that the dashboard does not call. */
const NOT_CALLED_BY_DASHBOARD = [
  "/.well-known/oauth-authorization-server",
  "/.well-known/oauth-protected-resource",
  "/api/health",
  "/api/health/ready",
  "/api/ingest",
  "/api/ingest/pipeline",
  "/api/telemetry/browser",
  "/metrics",
  "/oauth/register",
  "/oauth/revoke",
  "/oauth/token",
];

describe("ROUTES", () => {
  it("names every OpenAPI path except the written list the dashboard does not call", () => {
    const openapi = JSON.parse(openapiRaw) as { paths: Record<string, unknown> };
    const all = Object.keys(openapi.paths).sort();
    const notCalled = new Set(NOT_CALLED_BY_DASHBOARD);
    expect([...notCalled].filter((path) => !all.includes(path))).toEqual([]);
    expect([...ROUTES].filter((route) => notCalled.has(route))).toEqual([]);
    expect([...ROUTES].sort()).toEqual(all.filter((path) => !notCalled.has(path)));
  });
});

describe("routeTemplate", () => {
  it("names the server's template for concrete urls and other otherwise", () => {
    expect(routeTemplate("/api/tests?repo=a")).toBe("/api/tests");
    expect(routeTemplate("/api/tests/42/history?limit=60#top")).toBe(
      "/api/tests/{test_id}/history",
    );
    expect(routeTemplate("/api/admin/trackers/7/credential")).toBe(
      "/api/admin/trackers/{id}/credential",
    );
    expect(routeTemplate("/api/ci-runs/run-12/failures?repo=a")).toBe(
      "/api/ci-runs/{ci_run_id}/failures",
    );
    expect(routeTemplate("/api/unknown/path")).toBe("other");
  });
});

describe("tracedFetch", () => {
  it("makes the same request with no traceparent while telemetry is off", async () => {
    const fetch = vi.fn(() => Promise.resolve(new Response(null, { status: 200 })));
    vi.stubGlobal("fetch", fetch);
    const response = await tracedFetch("/api/tests", "/api/tests", {
      method: "GET",
      headers: { Accept: "application/json" },
    });
    expect(response.status).toBe(200);
    expect(fetch).toHaveBeenCalledWith("/api/tests", {
      method: "GET",
      headers: { Accept: "application/json" },
    });
  });

  it("adds traceparent and records the status or network error", async () => {
    const calls: Array<{ method: string; route: string }> = [];
    const done = vi.fn();
    const telemetry: Telemetry = {
      apiCall: (method, route) => {
        calls.push({ method, route });
        return { traceparent: "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb-01", done };
      },
      stop: () => {},
    };
    setTelemetry(telemetry);
    const fetch = vi.fn(() => Promise.resolve(new Response(null, { status: 201 })));
    vi.stubGlobal("fetch", fetch);
    await tracedFetch("/api/tests", "/api/tests?repo=a", {
      method: "post",
      headers: { "Content-Type": "application/json" },
      body: "{}",
    });
    expect(calls).toEqual([{ method: "POST", route: "/api/tests" }]);
    const init = (fetch.mock.calls[0] as unknown as [string, RequestInit])[1];
    const headers = init.headers as Headers;
    expect(headers.get("traceparent")).toBe(
      "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb-01",
    );
    expect(headers.get("Content-Type")).toBe("application/json");
    expect(init.method).toBe("post");
    expect(done).toHaveBeenCalledWith(201);
    expect(init.credentials).toBeUndefined();

    fetch.mockImplementationOnce(() => Promise.reject(new TypeError("offline")));
    await expect(tracedFetch("/api/repos", "/api/repos")).rejects.toThrow("offline");
    expect(done).toHaveBeenLastCalledWith(null);
  });

  it("never lets a telemetry failure break the request", async () => {
    setTelemetry({
      apiCall: () => {
        throw new Error("broken telemetry");
      },
      stop: () => {},
    });
    const fetch = vi.fn(() => Promise.resolve(new Response(null, { status: 200 })));
    vi.stubGlobal("fetch", fetch);
    const response = await tracedFetch("/api/repos", "/api/repos");
    expect(response.status).toBe(200);
    const init = (fetch.mock.calls[0] as unknown as [string, RequestInit?])[1];
    expect(init?.headers).toBeUndefined();
  });

  it("keeps the original init when Headers cannot be built", async () => {
    setTelemetry({
      apiCall: () => ({
        traceparent: "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb-01",
        done: vi.fn(),
      }),
      stop: () => {},
    });
    const fetch = vi.fn(() => Promise.resolve(new Response(null, { status: 200 })));
    vi.stubGlobal("fetch", fetch);
    const broken = "not a header list" as unknown as HeadersInit;
    await tracedFetch("/api/repos", "/api/repos", { headers: broken });
    expect(fetch).toHaveBeenCalledWith("/api/repos", { headers: broken });
  });
});
