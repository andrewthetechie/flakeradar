// The approval page's blind-click guard (finding F-DBLCLICK): Approve and Deny
// stay disabled until the page has been visible and focused for one second
// without a break AND has seen a real (trusted) pointer move or key press
// inside it. A pointer press or key press while the second is running restarts
// the full second, so steady clicking cannot arm the page. Any blur or hidden
// tab disarms it and restarts both the wait and the gesture requirement.
// Synthetic events (isTrusted false) never count.
import { useEffect, useState } from "react";
import { isTrustedEvent } from "./trustedEvent";

/** How long the page must stay visible and focused before a gesture can arm it. */
export const DECISION_GUARD_MS = 1000;

export function useDecisionGuard(): boolean {
  const [ready, setReady] = useState(false);

  useEffect(() => {
    let readyNow = false;
    let elapsed = false;
    let gestured = false;
    let active = false;
    let timer: number | null = null;

    const available = () => document.visibilityState === "visible" && document.hasFocus();

    const disarm = () => {
      active = false;
      elapsed = false;
      gestured = false;
      readyNow = false;
      if (timer !== null) {
        window.clearTimeout(timer);
        timer = null;
      }
      setReady(false);
    };

    const startTimer = () => {
      elapsed = false;
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        timer = null;
        elapsed = true;
        if (gestured && active && !readyNow) {
          readyNow = true;
          setReady(true);
        }
      }, DECISION_GUARD_MS);
    };

    const start = () => {
      if (!available()) {
        disarm();
        return;
      }
      if (active) return;
      active = true;
      startTimer();
    };

    const onGesture = (event: Event) => {
      if (!isTrustedEvent(event) || !available()) return;
      gestured = true;
      if (
        !elapsed &&
        active &&
        !readyNow &&
        (event.type === "pointerdown" || event.type === "keydown")
      ) {
        startTimer();
        return;
      }
      if (elapsed && active && !readyNow) {
        readyNow = true;
        setReady(true);
      }
    };

    document.addEventListener("visibilitychange", start);
    window.addEventListener("focus", start);
    window.addEventListener("blur", disarm);
    document.addEventListener("pointermove", onGesture, true);
    document.addEventListener("pointerdown", onGesture, true);
    document.addEventListener("keydown", onGesture, true);
    start();

    return () => {
      if (timer !== null) window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", start);
      window.removeEventListener("focus", start);
      window.removeEventListener("blur", disarm);
      document.removeEventListener("pointermove", onGesture, true);
      document.removeEventListener("pointerdown", onGesture, true);
      document.removeEventListener("keydown", onGesture, true);
    };
  }, []);

  return ready;
}
