// The ALTCHA proof-of-work widget, shown on the password step only once the
// server answers 401 with captcha_required. `altcha` is self-hosted: the import
// below is the whole dependency, it talks only to /api/auth/captcha, and it is
// loaded lazily so a login that never needs the challenge never downloads it.
import { useEffect, useRef, useState } from "react";

/** Loads the widget once per mount; overridable so tests need no network and
 *  no custom-element registry. */
export type WidgetLoader = () => Promise<unknown>;

const defaultLoader: WidgetLoader = () => import("altcha");

/**
 * Renders `<altcha-widget>` pointed at the challenge endpoint and reports the
 * solved payload up. The widget solves the proof of work on load and dispatches
 * `statechange` with `{state, payload}`; only a `verified` state produces a
 * payload — an error or an expiry clears whatever was held, so the sign-in
 * button never submits a stale proof.
 */
export function CaptchaField({
  onPayload,
  loadWidget = defaultLoader,
}: {
  onPayload: (payload: string | null) => void;
  loadWidget?: WidgetLoader;
}) {
  const [ready, setReady] = useState(false);
  const widgetRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    let cancelled = false;
    loadWidget().then(() => {
      if (!cancelled) setReady(true);
    });
    return () => {
      cancelled = true;
      onPayload(null);
    };
    // onPayload is a state setter; the loader identity is the caller's choice.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loadWidget]);

  useEffect(() => {
    const widget = widgetRef.current;
    if (!ready || !widget) return;
    const onState = (e: Event) => {
      const detail = (e as CustomEvent).detail as { state?: string; payload?: string } | undefined;
      onPayload(detail?.state === "verified" ? (detail.payload ?? null) : null);
    };
    widget.addEventListener("statechange", onState);
    return () => widget.removeEventListener("statechange", onState);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ready]);

  return (
    <div className="my-3" data-testid="captcha">
      {/* The widget fetches /api/auth/captcha itself and solves the challenge
          in a worker; until `ready`, nothing renders, so the element only
          exists once its definition is registered. */}
      {ready && <altcha-widget ref={widgetRef} challenge="/api/auth/captcha" auto="onload" />}
      {!ready && <p className="text-xs text-muted">Loading challenge…</p>}
    </div>
  );
}
