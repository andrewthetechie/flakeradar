// The telemetry module still loading when the User leaves: it never starts.
// Its own file, so that the mocked import is not already resolved.
import { render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import Root from "./Root";
import { anAuthState, jsonResponse, stubAuthFetch } from "../test/authStub";

const mocks = vi.hoisted(() => {
  let release: () => void = () => {};
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { startTelemetry: vi.fn(), gate, release: () => release(), requested: vi.fn() };
});
vi.mock("../telemetry/index", async () => {
  mocks.requested();
  await mocks.gate;
  return { startTelemetry: mocks.startTelemetry };
});

afterEach(() => vi.unstubAllGlobals());

describe("Root telemetry load", () => {
  it("does not start a module that arrives after the shell is gone", async () => {
    // The dashboard's own calls are not the subject: they stay unanswered.
    stubAuthFetch([
      ["/api/auth/state", () => jsonResponse(200, anAuthState({ telemetry: true }))],
      ["/api/", () => new Promise<Response>(() => {})],
    ]);
    const view = render(<Root />);
    await vi.waitFor(() => expect(mocks.requested).toHaveBeenCalled(), { timeout: 5000 });
    view.unmount();
    mocks.release();
    await import("../telemetry/index");
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(mocks.startTelemetry).not.toHaveBeenCalled();
    expect(screen.queryByRole("heading")).not.toBeInTheDocument();
  });
});
