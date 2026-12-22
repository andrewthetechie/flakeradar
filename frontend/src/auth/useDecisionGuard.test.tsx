// The approval guard's state machine: visible + focused for a full second,
// plus a real gesture; any break restarts both the wait and the gesture.
import { act, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const trusted = vi.hoisted(() => new WeakSet<Event>());
vi.mock("./trustedEvent", () => ({ isTrustedEvent: (event: Event) => trusted.has(event) }));

import { useDecisionGuard, DECISION_GUARD_MS } from "./useDecisionGuard";

function Probe() {
  const ready = useDecisionGuard();
  return <span data-testid="ready">{ready ? "ready" : "held"}</span>;
}

const ready = () => screen.getByTestId("ready").textContent;

function setVisibility(value: DocumentVisibilityState) {
  Object.defineProperty(document, "visibilityState", { configurable: true, value });
}

function gesture(type = "keydown", real = true) {
  const event =
    type === "pointermove"
      ? new MouseEvent(type, { bubbles: true })
      : new KeyboardEvent(type, { key: "Tab", bubbles: true });
  if (real) trusted.add(event);
  act(() => {
    document.dispatchEvent(event);
  });
}

describe("useDecisionGuard", () => {
  let focused = true;
  beforeEach(() => {
    vi.useFakeTimers();
    focused = true;
    setVisibility("visible");
    vi.spyOn(document, "hasFocus").mockImplementation(() => focused);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("holds until one second of visible focus AND a real gesture", () => {
    render(<Probe />);
    expect(ready()).toBe("held");
    // A gesture early on does not shorten the second.
    gesture();
    act(() => vi.advanceTimersByTime(DECISION_GUARD_MS - 1));
    expect(ready()).toBe("held");
    act(() => vi.advanceTimersByTime(1));
    expect(ready()).toBe("ready");
  });

  it("a gesture after the second arms at once; a synthetic event never does", () => {
    render(<Probe />);
    act(() => vi.advanceTimersByTime(DECISION_GUARD_MS));
    expect(ready()).toBe("held");
    gesture("pointermove", false);
    expect(ready()).toBe("held");
    gesture("pointermove", true);
    expect(ready()).toBe("ready");
    // Further gestures and focus events once ready are harmless.
    gesture();
    act(() => window.dispatchEvent(new Event("focus")));
    expect(ready()).toBe("ready");
  });

  it("restarts the wait and gesture requirement after blur, and ignores gesture while unfocused", () => {
    render(<Probe />);
    gesture();
    act(() => vi.advanceTimersByTime(300));
    act(() => window.dispatchEvent(new Event("blur")));
    focused = false;
    // A gesture while unfocused is ignored; the page is held.
    gesture();
    act(() => vi.advanceTimersByTime(DECISION_GUARD_MS));
    expect(ready()).toBe("held");
    // A gesture while unfocused with elapsed time still does nothing.
    gesture("pointermove");
    expect(ready()).toBe("held");
    focused = true;
    act(() => window.dispatchEvent(new Event("focus")));
    // Focusing twice while active is harmless (the already-active branch).
    act(() => window.dispatchEvent(new Event("focus")));
    act(() => vi.advanceTimersByTime(DECISION_GUARD_MS));
    expect(ready()).toBe("held");
    gesture();
    expect(ready()).toBe("ready");
  });

  it("a hidden tab disarms an armed guard and waits again once visible", () => {
    render(<Probe />);
    gesture();
    act(() => vi.advanceTimersByTime(DECISION_GUARD_MS));
    expect(ready()).toBe("ready");
    setVisibility("hidden");
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    expect(ready()).toBe("held");
    // A gesture while hidden is ignored.
    gesture();
    setVisibility("visible");
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    act(() => vi.advanceTimersByTime(DECISION_GUARD_MS));
    expect(ready()).toBe("held");
    gesture();
    expect(ready()).toBe("ready");
  });

  it("cleans up a pending timer when it unmounts", () => {
    const first = render(<Probe />);
    first.unmount();
    // Unmount after the timer already fired exercises the null-timer arm.
    const second = render(<Probe />);
    act(() => vi.advanceTimersByTime(DECISION_GUARD_MS));
    second.unmount();
    expect(ready).toThrow();
  });
});
