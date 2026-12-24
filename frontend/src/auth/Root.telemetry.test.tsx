// The shell's telemetry module lifecycle: loaded only for an alive signed-in
// User, and stopped with its queue dropped on a lost session and at log out.
import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import Root from "./Root";
import { fetchRepos, witnessUnauthorized } from "../api";
import { anAuthState, aMe, jsonResponse, stubAuthFetch } from "../test/authStub";

const mocks = vi.hoisted(() => ({ startTelemetry: vi.fn() }));
vi.mock("../telemetry/index", () => ({
  startTelemetry: mocks.startTelemetry,
}));

const wait = (fn: () => void) => vi.waitFor(fn, { timeout: 5000 });

const dashboardRoutes: Array<[string, () => Response]> = [
  ["/api/repos", () => jsonResponse(200, [])],
  [
    "/api/summary",
    () =>
      jsonResponse(200, {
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
      }),
  ],
  ["/api/tests", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
  ["/api/reports/summary", () => jsonResponse(200, { pending: 0, failed: 0 })],
  ["/api/jobs/summary", () => jsonResponse(200, { pipelines: [] })],
  ["/api/jobs", () => jsonResponse(200, { items: [], total: 0, page: 1, page_size: 50 })],
];

let stop: ReturnType<typeof vi.fn>;

beforeEach(() => {
  stop = vi.fn();
  mocks.startTelemetry.mockReset();
  mocks.startTelemetry.mockReturnValue({
    apiCall: vi.fn(() => ({
      traceparent: "00-00000000000000000000000000000001-0000000000000001-01",
      done: vi.fn(),
    })),
    stop,
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
  window.history.replaceState(null, "", "/");
});

describe("Root telemetry", () => {
  it("does not start on the login page even when the state says telemetry is true", async () => {
    stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ user: null, telemetry: true }))],
    ]);
    render(<Root />);
    await wait(() => expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument());
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(mocks.startTelemetry).not.toHaveBeenCalled();
  });

  it("starts for a signed-in User and stops when the session is lost", async () => {
    stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ telemetry: true }))],
      ...dashboardRoutes,
    ]);
    render(<Root />);
    await wait(() => expect(mocks.startTelemetry).toHaveBeenCalledTimes(1));
    expect(mocks.startTelemetry).toHaveBeenCalledWith({ onStopped: expect.any(Function) });
    expect(stop).not.toHaveBeenCalled();
    act(() => witnessUnauthorized());
    await wait(() => expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument());
    await wait(() => expect(stop).toHaveBeenCalledTimes(1));
  });

  it("sends no traceparent once the module stops itself", async () => {
    stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ telemetry: true }))],
      ...dashboardRoutes,
    ]);
    render(<Root />);
    await wait(() => expect(mocks.startTelemetry).toHaveBeenCalledTimes(1));
    const [{ onStopped }] = mocks.startTelemetry.mock.calls[0] as [{ onStopped: () => void }];
    const sentHeaders = async () => {
      await fetchRepos();
      const init = vi.mocked(globalThis.fetch).mock.lastCall?.[1];
      return new Headers(init?.headers);
    };
    expect((await sentHeaders()).has("traceparent")).toBe(true);
    onStopped();
    expect((await sentHeaders()).has("traceparent")).toBe(false);
  });

  it("shows the dashboard when the module cannot start", async () => {
    mocks.startTelemetry.mockImplementation(() => {
      throw new Error("broken");
    });
    stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ telemetry: true }))],
      ...dashboardRoutes,
    ]);
    render(<Root />);
    await wait(() => expect(mocks.startTelemetry).toHaveBeenCalledTimes(1));
    expect(await screen.findByRole("button", { name: /ada/ })).toBeInTheDocument();
    await expect(fetchRepos()).resolves.toEqual([]);
  });

  it("stops at log out before the server answers", async () => {
    const user = userEvent.setup();
    let signedOut = false;
    let releaseLogout: () => void = () => {};
    const logoutAnswer = new Promise<Response>((resolve) => {
      releaseLogout = () => resolve(new Response(null, { status: 204 }));
    });
    stubAuthFetch([
      [
        "/api/auth/logout",
        () => {
          signedOut = true;
          return logoutAnswer;
        },
      ],
      [
        "/api/auth/state",
        () => jsonResponse(200, anAuthState({ user: signedOut ? null : aMe(), telemetry: true })),
      ],
      ...dashboardRoutes,
    ]);
    render(<Root />);
    await wait(() => expect(mocks.startTelemetry).toHaveBeenCalled());
    await user.click(screen.getByRole("button", { name: /ada/ }));
    await user.click(screen.getByRole("menuitem", { name: "Log out" }));
    await wait(() => expect(stop).toHaveBeenCalledTimes(1));
    releaseLogout();
    await wait(() => expect(screen.getByRole("heading", { name: "Sign in" })).toBeInTheDocument());
  });
});
