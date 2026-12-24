// The dashboard module's batching, disabled state and error handling.
import { describe, expect, it, vi } from "vitest";
import {
  BATCH_INTERVAL_MS,
  startTelemetry,
  type DocumentLike,
  type TelemetryWindow,
  type Timers,
} from "./index";

interface Harness {
  win: TelemetryWindow;
  fetch: ReturnType<typeof vi.fn>;
  advance: (ms: number) => void;
  now: () => number;
  tick: () => void;
  setVisibility: (state: string) => void;
  timers: Timers;
  cleared: () => boolean;
  intervalMs: () => number | null;
  fire: (type: "error" | "unhandledrejection" | "pagehide", event: unknown) => void;
}

function harness(
  options: { navigation?: Record<string, unknown>[]; paint?: Record<string, unknown>[] } = {},
): Harness {
  const listeners = new Map<string, Set<(event: unknown) => void>>();
  const docListeners = new Set<() => void>();
  const add = (
    map: Map<string, Set<(event: unknown) => void>>,
    type: string,
    listener: (event: unknown) => void,
  ) => {
    const set = map.get(type) ?? new Set();
    set.add(listener);
    map.set(type, set);
  };
  let visibilityState = "visible";
  let current = 1_700_000_000_000;
  const state = {
    interval: null as (() => void) | null,
    cleared: false,
    ms: null as number | null,
  };
  const document: DocumentLike = {
    get visibilityState() {
      return visibilityState;
    },
    addEventListener: (_type, listener) => docListeners.add(listener),
    removeEventListener: (_type, listener) => docListeners.delete(listener),
  };
  const performance = {
    getEntriesByType: (type: string) =>
      type === "navigation"
        ? (options.navigation ?? [])
        : type === "paint"
          ? (options.paint ?? [])
          : [],
  };
  const win: TelemetryWindow = {
    location: { href: "http://localhost:8000/?repo=demo/shop" },
    document,
    performance,
    crypto: {
      getRandomValues: (array: Uint8Array) => {
        for (let i = 0; i < array.length; i++) array[i] = i + 1;
        return array;
      },
    },
    addEventListener: (type, listener) => add(listeners, type, listener),
    removeEventListener: (type, listener) => listeners.get(type)?.delete(listener),
  };
  const fetch = vi.fn((_input: RequestInfo | URL, _init?: RequestInit) =>
    Promise.resolve(new Response(null, { status: 204 })),
  );
  const timers: Timers = {
    setInterval: (handler, ms) => {
      state.interval = handler;
      state.ms = ms;
      return 1;
    },
    clearInterval: () => {
      state.cleared = true;
      state.interval = null;
    },
  };
  return {
    win,
    fetch,
    timers,
    now: () => current,
    advance: (ms) => {
      current += ms;
    },
    tick: () => state.interval?.(),
    setVisibility: (visibility) => {
      visibilityState = visibility;
      for (const listener of docListeners) listener();
    },
    cleared: () => state.cleared,
    intervalMs: () => state.ms,
    fire: (type, event) => {
      for (const listener of listeners.get(type) ?? []) listener(event);
    },
  };
}

function start(h: Harness) {
  const telemetry = startTelemetry({
    fetch: h.fetch as unknown as typeof fetch,
    now: h.now,
    timers: h.timers,
    window: h.win,
  });
  expect(h.intervalMs()).toBe(BATCH_INTERVAL_MS);
  return telemetry;
}

describe("startTelemetry", () => {
  it("batches a page load every ten seconds with its age at send time", () => {
    const h = harness({
      navigation: [
        {
          startTime: 0,
          duration: 830,
          requestStart: 10,
          responseStart: 50,
          domContentLoadedEventEnd: 500,
        },
      ],
      paint: [{ name: "first-contentful-paint", startTime: 420 }],
    });
    const telemetry = start(h);
    h.advance(1_200);
    h.tick();
    expect(h.fetch).toHaveBeenCalledTimes(1);
    const [url, init] = h.fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("/api/telemetry/browser");
    expect(init.method).toBe("POST");
    expect(initialHeaders(init)).toMatchObject({ "Content-Type": "application/json" });
    expect(init.keepalive).toBe(true);
    const body = JSON.parse(String(init.body)) as {
      v: number;
      records: Array<Record<string, unknown>>;
    };
    expect(body.v).toBe(1);
    expect(body.records).toEqual([
      {
        type: "page_load",
        age_ms: 1_200,
        duration_ms: 830,
        ttfb_ms: 40,
        dom_ms: 500,
        fcp_ms: 420,
      },
    ]);
    // Nothing is queued now, so another tick sends nothing.
    h.tick();
    expect(h.fetch).toHaveBeenCalledTimes(1);
    telemetry.stop();
    expect(h.cleared()).toBe(true);
  });

  it("sends when the page becomes hidden and on pagehide", () => {
    const h = harness();
    const telemetry = start(h);
    const call = telemetry.apiCall("get", "/api/tests");
    call.done(200);
    h.setVisibility("visible");
    expect(h.fetch).not.toHaveBeenCalled();
    h.setVisibility("hidden");
    expect(h.fetch).toHaveBeenCalledTimes(1);
    const second = telemetry.apiCall("POST", "/api/tests/1/quarantine");
    second.done(204);
    h.fire("pagehide", {});
    expect(h.fetch).toHaveBeenCalledTimes(2);
    telemetry.stop();
  });

  it("records an API call with the trace and span ids of its traceparent and its status", () => {
    const h = harness();
    const telemetry = start(h);
    const call = telemetry.apiCall("post", "/api/tests");
    expect(call.traceparent).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);
    const [version, traceId, spanId] = call.traceparent.split("-");
    expect(version).toBe("00");
    h.advance(31);
    call.done(204);
    call.done(500);
    const network = telemetry.apiCall("GET", "/api/repos");
    network.done(null);
    h.tick();
    const body = JSON.parse(String(h.fetch.mock.calls[0][1]?.body)) as {
      records: Array<Record<string, unknown>>;
    };
    expect(body.records[0]).toEqual({
      type: "api",
      age_ms: 0,
      trace_id: traceId,
      span_id: spanId,
      method: "POST",
      route: "/api/tests",
      status: 204,
      duration_ms: 31,
    });
    expect(body.records[1]).toMatchObject({ status: null, method: "GET", duration_ms: 0 });
    telemetry.stop();
  });

  it("records an uncaught error and an unhandled rejection without their messages", () => {
    const h = harness();
    const telemetry = start(h);
    h.fire("error", {
      error: new TypeError("SECRET-MESSAGE"),
      filename: "http://localhost:8000/assets/index-abc.js",
      lineno: 12,
      colno: 34,
    });
    h.fire("unhandledrejection", {
      reason: {
        name: "RangeError",
        message: "SECRET-REJECTION",
        stack:
          "RangeError: SECRET-REJECTION\n    at run (http://localhost:8000/assets/index-abc.js:56:78)",
      },
    });
    h.fire("error", {
      error: { name: "CustomError" },
      filename: "https://elsewhere.example/x.js",
      lineno: 0,
      colno: 0,
    });
    h.tick();
    const body = JSON.parse(String(h.fetch.mock.calls[0][1]?.body)) as {
      records: Array<Record<string, unknown>>;
    };
    expect(body.records).toEqual([
      {
        type: "error",
        age_ms: 0,
        error_type: "TypeError",
        script: "/assets/index-abc.js",
        line: 12,
        column: 34,
      },
      {
        type: "error",
        age_ms: 0,
        error_type: "RangeError",
        script: "/assets/index-abc.js",
        line: 56,
        column: 78,
      },
      {
        type: "error",
        age_ms: 0,
        error_type: "CustomError",
        script: "",
        line: 0,
        column: 0,
      },
    ]);
    expect(String(h.fetch.mock.calls[0][1]?.body)).not.toContain("SECRET");
    telemetry.stop();
  });

  it("never retries and never surfaces a telemetry failure", async () => {
    const h = harness();
    const rejecting = vi.fn((_url: string, _init?: RequestInit) =>
      Promise.reject(new Error("collector down")),
    );
    const telemetry = startTelemetry({
      fetch: rejecting as unknown as typeof fetch,
      now: h.now,
      timers: { setInterval: () => 1, clearInterval: () => {} },
      window: h.win,
    });
    telemetry.apiCall("GET", "/api/tests").done(200);
    // The interval handler is private; a hidden page uses the same flush.
    h.setVisibility("hidden");
    await Promise.resolve();
    expect(rejecting).toHaveBeenCalledTimes(1);
    // No retry and no queued failure for the next tick or hide.
    h.setVisibility("hidden");
    expect(rejecting).toHaveBeenCalledTimes(1);
    telemetry.stop();

    const throwing = vi.fn((_url: string, _init?: RequestInit) => {
      throw new Error("broken");
    });
    const second = startTelemetry({
      fetch: throwing as unknown as typeof fetch,
      now: h.now,
      timers: { setInterval: () => 1, clearInterval: () => {} },
      window: h.win,
    });
    second.apiCall("GET", "/api/tests").done(200);
    h.setVisibility("hidden");
    expect(throwing).toHaveBeenCalledTimes(1);
    second.stop();
  });

  it("stops listening and drops records after stop", () => {
    const h = harness();
    const telemetry = start(h);
    telemetry.apiCall("GET", "/api/tests").done(200);
    telemetry.stop();
    h.tick();
    h.setVisibility("hidden");
    h.fire("pagehide", {});
    telemetry.apiCall("GET", "/api/tests").done(200);
    h.setVisibility("hidden");
    expect(h.fetch).not.toHaveBeenCalled();
    // A second stop is harmless.
    telemetry.stop();
  });

  it("reads the first contentful paint that arrives after the navigation entry", () => {
    const h = harness({
      navigation: [
        {
          startTime: 0,
          loadEventEnd: 100,
          duration: 100,
          responseStart: 10,
          domContentLoadedEventEnd: 50,
        },
      ],
    });
    const callbacks: Array<(ms: number) => void> = [];
    h.win.performance.observePaint = (callback) => {
      callbacks.push(callback);
      return () => {};
    };
    const telemetry = start(h);
    for (const callback of callbacks) callback(420);
    h.tick();
    const body = JSON.parse(String(h.fetch.mock.calls[0][1]?.body)) as {
      records: Array<Record<string, unknown>>;
    };
    expect(body.records[0]).toMatchObject({ type: "page_load", fcp_ms: 420 });
    telemetry.stop();
  });

  it("caps the queue and the age so a long-hidden page cannot grow it forever", () => {
    const h = harness();
    const telemetry = start(h);
    for (let i = 0; i < 510; i++) telemetry.apiCall("GET", "/api/tests").done(200);
    h.advance(5_000_000);
    h.tick();
    const body = JSON.parse(String(h.fetch.mock.calls[0][1]?.body)) as {
      records: Array<Record<string, unknown>>;
    };
    expect(body.records.length).toBe(500);
    expect(body.records[0].age_ms).toBe(3_600_000);
    telemetry.stop();
  });
});

function initialHeaders(init: RequestInit): Record<string, string> {
  return init.headers as Record<string, string>;
}
