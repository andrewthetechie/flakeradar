// The dashboard's one clock (#368): every refresh cadence as a named value, and
// the two hooks that schedule by them. This is the cadence half of the same clock
// whose reading half lives in format.ts. It is caller-side — viewData.ts documents
// that "the caller keeps the clock and the React lifecycle", and guardedLoad.ts
// leaves its timers to the caller too — so it sits beside App rather than inside
// the load seam. No call site migrates here yet; the Tasks that migrate the two
// poll literals import these and delete their own.
import { useEffect } from "react";

/** The leaderboard's tick: the list re-reads every 30 s (App's `REFRESH_MS`). */
export const LEADERBOARD_POLL_MS = 30_000;

/** While reports are still landing, the caller re-asks every 5 s (issue #26). */
export const PENDING_REPORT_POLL_MS = 5_000;

/**
 * Calls `tick` every `ms`, starting one cadence after mount, and stops when the
 * caller unmounts or hands in a different `tick`. The effect keys on `tick`'s
 * identity and `ms` and nothing else, so a re-render that keeps the same tick —
 * exactly what a load hook's stable `refresh` gives — never restarts the phase.
 * The tick is fire-and-forget by design: no `await` and no overlap guard, so a
 * tick that lands while the previous request is still open behaves as the App's
 * interval effect does today.
 */
export function usePollInterval(tick: () => void | Promise<void>, ms: number): void {
  useEffect(() => {
    const timer = setInterval(() => void tick(), ms);
    return () => clearInterval(timer);
  }, [tick, ms]);
}

/**
 * Re-asks `refresh` every `ms`, but only while the caller says `active`: the
 * first round is armed by that flag alone, and each next round only once the
 * awaited `refresh` has resolved. Because `refresh` resolves when its run settles
 * and never rejects (guardedLoad.ts), every round is timed from a settled answer,
 * so a slow or failing request never stacks a second timer.
 *
 * The cleanup — which fires on unmount and whenever `active` goes false — cancels
 * both the armed timer and the pending round, so a run whose answer no longer
 * reports pending Reports stops being re-polled. That is why this hook never
 * re-reads `active` after the await: a change in it re-runs the effect, and its
 * cleanup has already disarmed the round that is in flight.
 */
export function useRepoll(active: boolean, refresh: () => Promise<void>, ms: number): void {
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const round = async () => {
      await refresh(); // resolves when the run settles, and never rejects
      if (!cancelled) timer = setTimeout(round, ms);
    };
    timer = setTimeout(round, ms);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [active, refresh, ms]);
}
