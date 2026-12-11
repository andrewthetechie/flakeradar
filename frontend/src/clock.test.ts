// The dashboard clock (#368): the two cadences and the two hooks that schedule by
// them, proven here once with fake timers instead of being implied by each
// component's suite. Every timing step is written in terms of the exported
// constants, so retuning one is caught here rather than drifting from App.tsx.
import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LEADERBOARD_POLL_MS, PENDING_REPORT_POLL_MS, usePollInterval, useRepoll } from "./clock";

/** A promise the test hands over by hand, for a refresh that answers late. */
interface Deferred {
  promise: Promise<void>;
  resolve: () => void;
}

function deferred(): Deferred {
  let resolve: () => void = () => {};
  const promise = new Promise<void>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

/** One round of the clock: advance the cadence, letting any awaited settle land. */
async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

afterEach(() => {
  vi.useRealTimers();
});

describe("cadences", () => {
  it("are today's two literals, unchanged", () => {
    expect(LEADERBOARD_POLL_MS).toBe(30_000);
    expect(PENDING_REPORT_POLL_MS).toBe(5_000);
  });
});

describe("usePollInterval", () => {
  it("fires the first tick one cadence in, then once per cadence", async () => {
    const tick = vi.fn();
    vi.useFakeTimers();
    renderHook(() => usePollInterval(tick, LEADERBOARD_POLL_MS));

    // Nothing before one cadence elapses — the App's interval never ticked early.
    await advance(LEADERBOARD_POLL_MS - 1);
    expect(tick).toHaveBeenCalledTimes(0);

    await advance(1);
    expect(tick).toHaveBeenCalledTimes(1);

    await advance(LEADERBOARD_POLL_MS);
    expect(tick).toHaveBeenCalledTimes(2);
  });

  it("stops ticking when the caller unmounts", async () => {
    const tick = vi.fn();
    vi.useFakeTimers();
    const { unmount } = renderHook(() => usePollInterval(tick, LEADERBOARD_POLL_MS));

    await advance(LEADERBOARD_POLL_MS);
    expect(tick).toHaveBeenCalledTimes(1);

    unmount();
    await advance(LEADERBOARD_POLL_MS * 2);
    expect(tick).toHaveBeenCalledTimes(1);
  });

  it("keeps its phase across a re-render with the same tick", async () => {
    const tick = vi.fn();
    vi.useFakeTimers();
    const { rerender } = renderHook(
      ({ fn }: { fn: () => void }) => usePollInterval(fn, LEADERBOARD_POLL_MS),
      {
        initialProps: { fn: tick },
      },
    );

    // A poll re-render partway through the cadence must not restart it: one tick
    // exactly at the cadence measured from mount, not from the re-render.
    await advance(10_000);
    rerender({ fn: tick });
    rerender({ fn: tick });
    await advance(LEADERBOARD_POLL_MS - 10_000);
    expect(tick).toHaveBeenCalledTimes(1);
  });

  it("restarts the cadence on a new tick identity", async () => {
    const first = vi.fn();
    const second = vi.fn();
    vi.useFakeTimers();
    const { rerender } = renderHook(
      ({ fn }: { fn: () => void }) => usePollInterval(fn, LEADERBOARD_POLL_MS),
      {
        initialProps: { fn: first },
      },
    );

    await advance(10_000);
    rerender({ fn: second });

    // The old phase is abandoned: neither tick lands 20 s after the swap…
    await advance(20_000);
    expect(first).toHaveBeenCalledTimes(0);
    expect(second).toHaveBeenCalledTimes(0);

    // …and the new one ticks a full cadence after it was installed.
    await advance(10_000);
    expect(second).toHaveBeenCalledTimes(1);
    expect(first).toHaveBeenCalledTimes(0);
  });

  it("fires the next tick even while a previous one never settles", async () => {
    // Fire-and-forget by design: no await, no overlap guard.
    const tick = vi.fn(() => new Promise<void>(() => {}));
    vi.useFakeTimers();
    renderHook(() => usePollInterval(tick, LEADERBOARD_POLL_MS));

    await advance(LEADERBOARD_POLL_MS);
    expect(tick).toHaveBeenCalledTimes(1);

    await advance(LEADERBOARD_POLL_MS);
    expect(tick).toHaveBeenCalledTimes(2);
  });
});

describe("useRepoll", () => {
  it("arms nothing while the caller is inactive", async () => {
    const refresh = vi.fn(async () => {});
    vi.useFakeTimers();
    renderHook(() => useRepoll(false, refresh, PENDING_REPORT_POLL_MS));

    await advance(PENDING_REPORT_POLL_MS * 4);
    expect(refresh).toHaveBeenCalledTimes(0);
  });

  it("re-asks once per cadence while the caller is active", async () => {
    const refresh = vi.fn(async () => {});
    vi.useFakeTimers();
    const { rerender } = renderHook(
      ({ on }: { on: boolean }) => useRepoll(on, refresh, PENDING_REPORT_POLL_MS),
      { initialProps: { on: true } },
    );

    await advance(PENDING_REPORT_POLL_MS - 1);
    expect(refresh).toHaveBeenCalledTimes(0);

    // One act per round: the next round only exists once the last one settled.
    await advance(1);
    expect(refresh).toHaveBeenCalledTimes(1);

    await advance(PENDING_REPORT_POLL_MS);
    expect(refresh).toHaveBeenCalledTimes(2);

    // A re-render that keeps `active` true does not add a second timer.
    rerender({ on: true });
    await advance(PENDING_REPORT_POLL_MS);
    expect(refresh).toHaveBeenCalledTimes(3);
  });

  it("never stacks a round onto a slow answer", async () => {
    const slow = deferred();
    const refresh = vi
      .fn()
      .mockReturnValueOnce(slow.promise)
      .mockImplementation(async () => {});
    vi.useFakeTimers();
    renderHook(() => useRepoll(true, refresh, PENDING_REPORT_POLL_MS));

    await advance(PENDING_REPORT_POLL_MS);
    expect(refresh).toHaveBeenCalledTimes(1);

    // Several cadences pass with the round still open: no second request is armed.
    await advance(PENDING_REPORT_POLL_MS * 3);
    expect(refresh).toHaveBeenCalledTimes(1);

    // The next round is timed from the settle, not from the cadence it missed.
    await advance(0);
    slow.resolve();
    await advance(0);
    expect(refresh).toHaveBeenCalledTimes(1);

    await advance(PENDING_REPORT_POLL_MS);
    expect(refresh).toHaveBeenCalledTimes(2);
  });

  it("stops re-polling when the caller goes inactive mid-round", async () => {
    const pending = deferred();
    const refresh = vi
      .fn()
      .mockReturnValueOnce(pending.promise)
      .mockImplementation(async () => {});
    vi.useFakeTimers();
    const { rerender } = renderHook(
      ({ on }: { on: boolean }) => useRepoll(on, refresh, PENDING_REPORT_POLL_MS),
      { initialProps: { on: true } },
    );

    await advance(PENDING_REPORT_POLL_MS);
    expect(refresh).toHaveBeenCalledTimes(1);

    // The answer no longer reports pending Reports: the round is disarmed even
    // though the hook never re-reads `active` after its await.
    rerender({ on: false });
    pending.resolve();
    await advance(0);

    await advance(PENDING_REPORT_POLL_MS * 3);
    expect(refresh).toHaveBeenCalledTimes(1);
  });
});
