// The dashboard's telemetry module: it collects page load timings, API call
// timings and browser errors, batches them, and sends them to this instance.
// It is loaded with `import()` only when `/api/auth/state` says telemetry is on
// for a signed-in User, so the login page sends nothing. It never retries and
// never shows an error about telemetry. (ADR 0020)

/** One API call's trace context, handed to the fetch wrapper. */
export interface Telemetry {
  apiCall(
    method: string,
    route: string,
  ): {
    /** The W3C `traceparent` header that joins the server's span. */
    traceparent: string;
    /** Records the call's end; `null` means a network error. */
    done(status: number | null): void;
  };
  /** Stops timers and listeners and drops unsent records. */
  stop(): void;
}

/** The timers the module uses, injected so a test can control them. */
export interface Timers {
  setInterval(handler: () => void, ms: number): number;
  clearInterval(id: number): void;
}

/** One entry of the browser's `paint` timing list. */
export interface PaintEntry {
  name: string;
  startTime: number;
}

/** The browser's `performance` surface, narrowed to what the module reads. */
export interface PerformanceLike {
  getEntriesByType(type: string): Array<Record<string, unknown>>;
  observePaint?(callback: (fcpMs: number) => void): () => void;
}

/** The browser's `document` surface, narrowed to visibility changes. */
export interface DocumentLike {
  visibilityState: string;
  addEventListener(type: "visibilitychange", listener: () => void): void;
  removeEventListener(type: "visibilitychange", listener: () => void): void;
}

/** The browser's random source, narrowed to `getRandomValues`. */
export interface CryptoLike {
  getRandomValues?(array: Uint8Array<ArrayBuffer>): unknown;
}

/** The browser's `window` surface, narrowed to what the module reads. */
export interface TelemetryWindow {
  location: { href: string };
  document: DocumentLike;
  performance: PerformanceLike;
  crypto?: CryptoLike;
  addEventListener(
    type: "error" | "unhandledrejection" | "pagehide",
    listener: (event: unknown) => void,
  ): void;
  removeEventListener(
    type: "error" | "unhandledrejection" | "pagehide",
    listener: (event: unknown) => void,
  ): void;
}

/** What the module reads from the page; a test can inject any part. */
export interface Deps {
  fetch: typeof fetch;
  now: () => number;
  timers: Timers;
  window: TelemetryWindow;
  /** Called when the module stops itself, for example after an intake 401. */
  onStopped?: () => void;
}

/** How often a non-empty queue is sent. */
export const BATCH_INTERVAL_MS = 10_000;

/** The most encoded bytes one batch body may hold, below the intake's 64 KiB. */
export const MAX_BODY_BYTES = 60 * 1024;

/** The longest script path sent to the server. */
const MAX_SCRIPT_CHARS = 512;

/** The oldest age the server accepts, in milliseconds. */
const MAX_AGE_MS = 3_600_000;

/** The most recent records kept before an old one is dropped. */
const MAX_PENDING = 500;

/** The pages that already queued their page load in this navigation. */
const pageLoadSeen = new WeakSet<TelemetryWindow>();

/** The UTF-8 byte length of `text`. */
function byteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

/** A page load waiting to be sent. */
interface PendingPageLoad {
  at: number;
  kind: "page_load";
  durationMs: number;
  ttfbMs: number;
  domMs: number;
  fcpMs: number | null;
}

/** An API call waiting to be sent. */
interface PendingApi {
  at: number;
  kind: "api";
  traceId: string;
  spanId: string;
  method: string;
  route: string;
  status: number | null;
  durationMs: number;
}

/** A browser error waiting to be sent. */
interface PendingError {
  at: number;
  kind: "error";
  errorType: string;
  script: string;
  line: number;
  column: number;
}

type Pending = PendingPageLoad | PendingApi | PendingError;

/** A finite non-negative number from a timing field, or 0. */
function timing(value: unknown): number {
  const number = Number(value);
  return Number.isFinite(number) && number >= 0 ? number : 0;
}

/** A non-negative integer from a line or column, or 0. */
function coordinate(value: unknown): number {
  const number = Number(value);
  return Number.isFinite(number) && number > 0 ? Math.min(0xffff_ffff, Math.trunc(number)) : 0;
}

/** The standard error constructor name, or `"Error"` for a non-error value. */
function errorTypeOf(value: unknown): string {
  if (value && typeof value === "object" && "name" in value) {
    const name = (value as { name?: unknown }).name;
    if (typeof name === "string" && name.length > 0) return name.slice(0, 64);
  }
  return "Error";
}

/** The bounded pathname of `filename` when it is this origin, else empty. */
function scriptPath(filename: string, href: string): string {
  if (filename === "") return "";
  try {
    const url = new URL(filename, href);
    const page = new URL(href);
    if (url.origin !== page.origin) return "";
    return url.pathname.length <= MAX_SCRIPT_CHARS ? url.pathname : "";
  } catch {
    return "";
  }
}

/** A location parsed from a stack trace, for an unhandled rejection. */
function rejectionLocation(
  reason: unknown,
  href: string,
): { script: string; line: number; column: number } {
  if (reason && typeof reason === "object") {
    const record = reason as {
      fileName?: unknown;
      lineNumber?: unknown;
      columnNumber?: unknown;
      stack?: unknown;
    };
    if (typeof record.fileName === "string") {
      return {
        script: scriptPath(record.fileName, href),
        line: coordinate(record.lineNumber),
        column: coordinate(record.columnNumber),
      };
    }
    if (typeof record.stack === "string") {
      const match = /([^()\s]+):(\d+):(\d+)/.exec(record.stack);
      if (match) {
        return {
          script: scriptPath(match[1], href),
          line: coordinate(match[2]),
          column: coordinate(match[3]),
        };
      }
    }
  }
  return { script: "", line: 0, column: 0 };
}

/** Hexadecimal random bytes from the browser's cryptographic source. */
function randomHex(win: TelemetryWindow, bytes: number): string {
  const values = new Uint8Array(bytes);
  if (win.crypto?.getRandomValues) {
    win.crypto.getRandomValues(values);
  } else {
    for (let i = 0; i < values.length; i++) values[i] = Math.floor(Math.random() * 256);
  }
  if (values.every((value) => value === 0)) values[bytes - 1] = 1;
  return Array.from(values, (value) => value.toString(16).padStart(2, "0")).join("");
}

/** The default browser dependencies. */
function defaultDeps(): Deps {
  const win = globalThis.window;
  const timers: Timers = {
    setInterval: (handler, ms) => win.setInterval(handler, ms),
    clearInterval: (id) => win.clearInterval(id),
  };
  const doc: DocumentLike = {
    get visibilityState() {
      return win.document.visibilityState;
    },
    addEventListener: (type, listener) => win.document.addEventListener(type, listener),
    removeEventListener: (type, listener) => win.document.removeEventListener(type, listener),
  };
  const perf = win.performance as Performance & {
    getEntriesByType?: (type: string) => PerformanceEntryList;
  };
  const observerCtor =
    (win as unknown as { PerformanceObserver?: typeof PerformanceObserver }).PerformanceObserver ??
    (typeof PerformanceObserver === "function" ? PerformanceObserver : undefined);
  const performance: PerformanceLike = {
    getEntriesByType: (type) =>
      typeof perf?.getEntriesByType === "function"
        ? (perf.getEntriesByType(type) as unknown as Array<Record<string, unknown>>)
        : [],
    ...(observerCtor
      ? {
          observePaint: (callback: (fcpMs: number) => void) => {
            const observer = new observerCtor((list: PerformanceObserverEntryList) => {
              for (const entry of list.getEntries()) {
                if (entry.name === "first-contentful-paint") callback(timing(entry.startTime));
              }
            });
            observer.observe({ type: "paint", buffered: true });
            return () => observer.disconnect();
          },
        }
      : {}),
  };
  return {
    fetch: (input, init) => globalThis.fetch(input, init),
    now: () => Date.now(),
    timers,
    window: {
      location: { href: win.location.href },
      document: doc,
      performance,
      crypto: win.crypto
        ? {
            getRandomValues: (array) => {
              win.crypto.getRandomValues(array);
            },
          }
        : undefined,
      addEventListener: (type, listener) => win.addEventListener(type, listener as EventListener),
      removeEventListener: (type, listener) =>
        win.removeEventListener(type, listener as EventListener),
    },
  };
}

/** Starts collecting and sending the dashboard's records. */
export function startTelemetry(overrides: Partial<Deps> = {}): Telemetry {
  const defaults = defaultDeps();
  const deps: Deps = {
    ...defaults,
    ...overrides,
    // A partial timers or window is not merged: a caller passes the whole one.
  };
  const win = deps.window;
  const pending: Pending[] = [];

  const push = (record: Pending) => {
    if (pending.length >= MAX_PENDING) pending.shift();
    pending.push(record);
  };

  /** Turns a pending record into the wire shape with its age at send time. */
  const wire = (record: Pending, sentAt: number): Record<string, unknown> => {
    const age_ms = Math.min(MAX_AGE_MS, Math.max(0, Math.round(sentAt - record.at)));
    if (record.kind === "page_load") {
      return {
        type: "page_load",
        age_ms,
        duration_ms: record.durationMs,
        ttfb_ms: record.ttfbMs,
        dom_ms: record.domMs,
        ...(record.fcpMs === null ? {} : { fcp_ms: record.fcpMs }),
      };
    }
    if (record.kind === "api") {
      return {
        type: "api",
        age_ms,
        trace_id: record.traceId,
        span_id: record.spanId,
        method: record.method,
        route: record.route,
        status: record.status,
        duration_ms: record.durationMs,
      };
    }
    return {
      type: "error",
      age_ms,
      error_type: record.errorType,
      script: record.script,
      line: record.line,
      column: record.column,
    };
  };

  let stopped = false;
  let stopNow = () => {
    stopped = true;
    pending.length = 0;
  };

  /** Sends one encoded batch, stopping the module when the intake refuses it. */
  const sendBatch = (lines: string[], keepalive: boolean) => {
    const body = `{"v":1,"records":[${lines.join(",")}]}`;
    try {
      const init: RequestInit = {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body,
        credentials: "same-origin",
      };
      if (keepalive) init.keepalive = true;
      const result = deps.fetch("/api/telemetry/browser", init);
      void Promise.resolve(result).then(
        (response) => {
          if (response.status === 401) stopNow();
        },
        () => {},
      );
    } catch {
      // Telemetry never changes what the dashboard does.
    }
  };

  /** Sends what is queued once, never retrying and never surfacing an error. */
  const flush = (keepalive: boolean) => {
    if (pending.length === 0) return;
    const sentAt = deps.now();
    const lines = pending
      .splice(0, pending.length)
      .map((record) => JSON.stringify(wire(record, sentAt)));
    const baseBytes = byteLength('{"v":1,"records":[]}');
    let batch: string[] = [];
    let bytes = baseBytes;
    for (const line of lines) {
      const lineBytes = byteLength(line);
      const added = lineBytes + (batch.length > 0 ? 1 : 0);
      if (batch.length > 0 && bytes + added > MAX_BODY_BYTES) {
        sendBatch(batch, keepalive);
        batch = [];
        bytes = baseBytes;
      }
      bytes += lineBytes + (batch.length > 0 ? 1 : 0);
      batch.push(line);
    }
    if (batch.length > 0) sendBatch(batch, keepalive);
  };

  // The page load, from the navigation timing and the first contentful paint.
  const nav = pageLoadSeen.has(win) ? undefined : win.performance.getEntriesByType("navigation")[0];
  if (nav) {
    pageLoadSeen.add(win);
    const start = timing(nav.startTime);
    const end = timing(nav.loadEventEnd);
    const durationMs = timing(nav.duration) || Math.max(0, end - start);
    const requestStart = typeof nav.requestStart === "number" ? timing(nav.requestStart) : start;
    const ttfbMs = Math.max(0, timing(nav.responseStart) - requestStart);
    const domMs = Math.max(0, timing(nav.domContentLoadedEventEnd) - start);
    const paint = win.performance
      .getEntriesByType("paint")
      .find((entry) => entry.name === "first-contentful-paint");
    const fcpMs = paint ? timing(paint.startTime) : null;
    push({
      at: deps.now(),
      kind: "page_load",
      durationMs,
      ttfbMs,
      domMs,
      fcpMs,
    });
  }
  // First contentful paint can arrive after the navigation entry.
  const stopPaint = win.performance.observePaint?.((fcpMs) => {
    const load = pending.find(
      (record): record is PendingPageLoad => record.kind === "page_load" && record.fcpMs === null,
    );
    if (load) load.fcpMs = timing(fcpMs);
  });

  const href = win.location.href;
  const onError = (event: unknown) => {
    try {
      const ev = event as {
        error?: unknown;
        filename?: unknown;
        lineno?: unknown;
        colno?: unknown;
      };
      push({
        at: deps.now(),
        kind: "error",
        errorType: errorTypeOf(ev.error),
        script: scriptPath(typeof ev.filename === "string" ? ev.filename : "", href),
        line: coordinate(ev.lineno),
        column: coordinate(ev.colno),
      });
    } catch {
      // Ignore a malformed event.
    }
  };
  const onRejection = (event: unknown) => {
    try {
      const reason = (event as { reason?: unknown } | null)?.reason;
      const location = rejectionLocation(reason, href);
      push({
        at: deps.now(),
        kind: "error",
        errorType: errorTypeOf(reason),
        ...location,
      });
    } catch {
      // Ignore a malformed rejection.
    }
  };
  const onVisibility = () => {
    if (win.document.visibilityState === "hidden") flush(true);
  };
  const onPageHide = () => flush(true);

  win.addEventListener("error", onError);
  win.addEventListener("unhandledrejection", onRejection);
  win.addEventListener("pagehide", onPageHide);
  win.document.addEventListener("visibilitychange", onVisibility);
  const interval = deps.timers.setInterval(() => flush(false), BATCH_INTERVAL_MS);

  const stop = () => {
    if (stopped) return;
    stopped = true;
    deps.timers.clearInterval(interval);
    stopPaint?.();
    win.removeEventListener("error", onError);
    win.removeEventListener("unhandledrejection", onRejection);
    win.removeEventListener("pagehide", onPageHide);
    win.document.removeEventListener("visibilitychange", onVisibility);
    pending.length = 0;
    try {
      deps.onStopped?.();
    } catch {
      // Telemetry never changes what the dashboard does.
    }
  };
  stopNow = stop;

  return {
    apiCall(method: string, route: string) {
      const traceId = randomHex(win, 16);
      const spanId = randomHex(win, 8);
      const started = deps.now();
      let finished = false;
      return {
        traceparent: `00-${traceId}-${spanId}-01`,
        done(status: number | null) {
          if (finished || stopped) return;
          finished = true;
          try {
            const ended = deps.now();
            push({
              at: ended,
              kind: "api",
              traceId,
              spanId,
              method: method.toUpperCase(),
              route,
              status: typeof status === "number" && Number.isFinite(status) ? status : null,
              durationMs: Math.max(0, ended - started),
            });
          } catch {
            // Ignore a record that cannot be built.
          }
        },
      };
    },
    stop,
  };
}
