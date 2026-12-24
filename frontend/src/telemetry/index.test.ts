// The dashboard module's batching, disabled state and error handling.
import { describe, expect, it, vi } from "vitest";
import {
  BATCH_INTERVAL_MS,
  MAX_BATCH_RECORDS,
  MAX_BODY_BYTES,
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
    observePaint: () => () => {},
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
  const fetch = vi.fn(() => Promise.resolve(new Response(null, { status: 204 })));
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

function callOf(h: Harness, index = 0): [string, RequestInit] {
  return h.fetch.mock.calls[index] as unknown as [string, RequestInit];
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
    const [url, init] = callOf(h);
    expect(url).toBe("/api/telemetry/browser");
    expect(init.method).toBe("POST");
    expect(initialHeaders(init)).toMatchObject({ "Content-Type": "application/json" });
    expect(init.keepalive).toBeUndefined();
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
    expect(callOf(h, 0)[1].keepalive).toBe(true);
    const second = telemetry.apiCall("POST", "/api/tests/1/quarantine");
    second.done(204);
    h.fire("pagehide", {});
    expect(h.fetch).toHaveBeenCalledTimes(2);
    expect(callOf(h, 1)[1].keepalive).toBe(true);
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
    const body = JSON.parse(String(callOf(h)[1].body)) as {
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
    const body = JSON.parse(String(callOf(h)[1].body)) as {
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
    expect(String(callOf(h)[1].body)).not.toContain("SECRET");
    telemetry.stop();
  });

  it("never retries and never surfaces a telemetry failure", async () => {
    const h = harness();
    const rejecting = vi.fn(() => Promise.reject(new Error("collector down")));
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

    const throwing = vi.fn(() => {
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
    const body = JSON.parse(String(callOf(h)[1].body)) as {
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
    const records = bodiesOf(h).flatMap((body) => body.records);
    expect(records.length).toBe(500);
    expect(records[0].age_ms).toBe(3_600_000);
    telemetry.stop();
  });

  it("splits batches at 60 KiB of encoded bytes and bounds a script path", () => {
    const h = harness();
    const telemetry = start(h);
    const longScript = `http://localhost:8000/${"a".repeat(600)}`;
    for (let i = 0; i < 500; i++) {
      h.fire("error", {
        error: new TypeError("boom"),
        filename: i === 0 ? longScript : `http://localhost:8000/assets/${"s".repeat(400)}-${i}.js`,
        lineno: 1,
        colno: 1,
      });
    }
    h.tick();
    expect(h.fetch.mock.calls.length).toBeGreaterThan(1);
    const encoder = new TextEncoder();
    let total = 0;
    for (let index = 0; index < h.fetch.mock.calls.length; index++) {
      const init = callOf(h, index)[1];
      expect(init.keepalive).toBeUndefined();
      const body = String(init.body);
      expect(encoder.encode(body).length).toBeLessThanOrEqual(MAX_BODY_BYTES);
      const parsed = JSON.parse(body) as { records: Array<Record<string, unknown>> };
      total += parsed.records.length;
      if (index === 0) expect(parsed.records[0].script).toBe("");
    }
    expect(total).toBe(500);
    telemetry.stop();
  });

  it("sends 350 API calls in a normal 10 second window without loss", () => {
    const h = harness();
    const telemetry = start(h);
    for (let i = 0; i < 350; i++) telemetry.apiCall("GET", "/api/tests").done(200);
    h.tick();
    let total = 0;
    for (let index = 0; index < h.fetch.mock.calls.length; index++) {
      const init = callOf(h, index)[1];
      expect(init.keepalive).toBeUndefined();
      const body = String(init.body);
      expect(new TextEncoder().encode(body).length).toBeLessThanOrEqual(MAX_BODY_BYTES);
      total += (JSON.parse(body) as { records: unknown[] }).records.length;
    }
    expect(total).toBe(350);
    telemetry.stop();
  });

  it("splits 250 small records into 3 batches of at most 100 and loses none", () => {
    const h = harness();
    const telemetry = start(h);
    for (let i = 0; i < 250; i++) telemetry.apiCall("GET", `/api/tests/${i}`).done(200);
    h.tick();
    const batches = bodiesOf(h).map((body) => body.records);
    expect(batches).toHaveLength(3);
    for (const batch of batches) expect(batch.length).toBeLessThanOrEqual(MAX_BATCH_RECORDS);
    expect(batches.flat().map((record) => record.route)).toEqual(
      Array.from({ length: 250 }, (_, i) => `/api/tests/${i}`),
    );
    telemetry.stop();
  });

  it("queues the page load only once per navigation", () => {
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
    });
    const first = start(h);
    h.tick();
    first.stop();
    const second = start(h);
    second.apiCall("GET", "/api/tests").done(200);
    h.tick();
    expect(h.fetch).toHaveBeenCalledTimes(2);
    const secondBody = JSON.parse(String(callOf(h, 1)[1].body)) as {
      records: Array<Record<string, unknown>>;
    };
    expect(secondBody.records.map((record) => record.type)).toEqual(["api"]);
    second.stop();
  });

  it("stops and drops its queue after an intake 401", async () => {
    const h = harness();
    const onStopped = vi.fn();
    h.fetch.mockImplementationOnce(() => Promise.resolve(new Response(null, { status: 401 })));
    const telemetry = startTelemetry({
      fetch: h.fetch as unknown as typeof fetch,
      now: h.now,
      timers: h.timers,
      window: h.win,
      onStopped,
    });
    telemetry.apiCall("GET", "/api/tests").done(200);
    h.tick();
    // A record queued while the refused batch is in flight is dropped too.
    telemetry.apiCall("GET", "/api/summary").done(200);
    await Promise.resolve();
    await Promise.resolve();
    expect(onStopped).toHaveBeenCalledTimes(1);
    expect(h.cleared()).toBe(true);
    h.tick();
    h.setVisibility("hidden");
    h.fire("pagehide", {});
    telemetry.apiCall("GET", "/api/tests").done(404);
    h.tick();
    expect(h.fetch).toHaveBeenCalledTimes(1);
    telemetry.stop();
    expect(onStopped).toHaveBeenCalledTimes(1);
  });
});

function sentRecords(h: Harness): Array<Record<string, unknown>> {
  h.tick();
  return bodiesOf(h).flatMap((body) => body.records);
}

describe("startTelemetry with hostile or odd values", () => {
  it("names a thrown non-error Error and sends no location it cannot read", () => {
    const h = harness();
    const telemetry = start(h);
    h.fire("error", { error: "SECRET-STRING", filename: "", lineno: -1, colno: "x" });
    h.fire("error", { error: { name: "" }, filename: 7 });
    h.fire("error", { error: { name: 7 }, filename: "http://[" });
    h.fire("unhandledrejection", { reason: "SECRET-REASON" });
    h.fire("unhandledrejection", { reason: { stack: "no location here" } });
    h.fire("unhandledrejection", { reason: {} });
    const records = sentRecords(h);
    expect(records).toHaveLength(6);
    for (const record of records) {
      expect(record).toMatchObject({ error_type: "Error", script: "", line: 0, column: 0 });
    }
    expect(String(callOf(h)[1].body)).not.toContain("SECRET");
    telemetry.stop();
  });

  it("reads the location a rejection names in fileName and lineNumber", () => {
    const h = harness();
    const telemetry = start(h);
    h.fire("unhandledrejection", {
      reason: {
        name: "TypeError",
        fileName: "http://localhost:8000/assets/app.js",
        lineNumber: 3,
        columnNumber: 9,
      },
    });
    expect(sentRecords(h)[0]).toMatchObject({ script: "/assets/app.js", line: 3, column: 9 });
    telemetry.stop();
  });

  it("drops an event or call it cannot read and records the next one", () => {
    const h = harness();
    let broken = false;
    const telemetry = startTelemetry({
      fetch: h.fetch as unknown as typeof fetch,
      now: () => {
        if (broken) throw new Error("no clock");
        return h.now();
      },
      timers: h.timers,
      window: h.win,
    });
    const hostile = {
      get error(): never {
        throw new Error("hostile");
      },
      get reason(): never {
        throw new Error("hostile");
      },
    };
    const call = telemetry.apiCall("GET", "/api/repos");
    broken = true;
    expect(() => {
      h.fire("error", hostile);
      h.fire("unhandledrejection", hostile);
      call.done(200);
    }).not.toThrow();
    broken = false;
    telemetry.apiCall("GET", "/api/tests").done(200);
    expect(sentRecords(h).map((record) => record.route)).toEqual(["/api/tests"]);
    telemetry.stop();
  });

  it("stops even when the stop callback throws", () => {
    const h = harness();
    const telemetry = startTelemetry({
      timers: h.timers,
      window: h.win,
      onStopped: () => {
        throw new Error("broken");
      },
    });
    expect(() => telemetry.stop()).not.toThrow();
    expect(h.cleared()).toBe(true);
  });

  it("never sends an all-zero trace or span id", () => {
    const h = harness();
    h.win.crypto = { getRandomValues: () => {} };
    const telemetry = start(h);
    expect(telemetry.apiCall("GET", "/api/tests").traceparent).toBe(
      `00-${"0".repeat(31)}1-${"0".repeat(15)}1-01`,
    );
    telemetry.stop();
  });

  it("uses the load event when the duration is missing and ignores a paint with no page load", () => {
    const h = harness({ navigation: [{ startTime: 5, loadEventEnd: 105 }] });
    let paint: (ms: number) => void = () => {};
    h.win.performance.observePaint = (callback) => {
      paint = callback;
      return () => {};
    };
    const telemetry = start(h);
    expect(sentRecords(h)[0]).toMatchObject({ type: "page_load", duration_ms: 100 });
    paint(420);
    h.tick();
    expect(h.fetch).toHaveBeenCalledTimes(1);
    telemetry.stop();
  });
});

describe("startTelemetry in a browser that lacks an API", () => {
  it("still joins calls to a trace without a cryptographic source", () => {
    const h = harness();
    delete h.win.crypto;
    const telemetry = start(h);
    const call = telemetry.apiCall("GET", "/api/tests");
    expect(call.traceparent).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);
    call.done(200);
    expect(sentRecords(h)).toHaveLength(1);
    telemetry.stop();
  });

  it("starts and stops an injected window with no paint observer", () => {
    const h = harness();
    delete h.win.performance.observePaint;
    const telemetry = start(h);
    telemetry.apiCall("GET", "/api/tests").done(200);
    expect(sentRecords(h)).toHaveLength(1);
    telemetry.stop();
    expect(h.cleared()).toBe(true);
  });

  it("sends API calls with no crypto, paint observer or timing list", () => {
    vi.useFakeTimers();
    const fetch = vi.fn(() => Promise.resolve(new Response(null, { status: 204 })));
    vi.stubGlobal("fetch", fetch);
    vi.stubGlobal("PerformanceObserver", undefined);
    vi.stubGlobal("crypto", undefined);
    vi.stubGlobal("performance", {});
    try {
      const telemetry = startTelemetry();
      telemetry.apiCall("GET", "/api/tests").done(200);
      vi.advanceTimersByTime(BATCH_INTERVAL_MS);
      const init = (fetch.mock.calls[0] as unknown as [string, RequestInit])[1];
      const body = JSON.parse(String(init.body)) as { records: Array<Record<string, unknown>> };
      expect(body.records.map((record) => record.type)).toEqual(["api"]);
      telemetry.stop();
    } finally {
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });
});

describe("startTelemetry in the browser", () => {
  it("reads the page, sends on the timer and on hiding, and lets go at stop", () => {
    vi.useFakeTimers();
    const fetch = vi.fn(() => Promise.resolve(new Response(null, { status: 204 })));
    const disconnect = vi.fn();
    let paint: PerformanceObserverCallback = () => {};
    vi.stubGlobal("fetch", fetch);
    vi.stubGlobal(
      "PerformanceObserver",
      class {
        constructor(callback: PerformanceObserverCallback) {
          paint = callback;
        }
        observe() {}
        disconnect = disconnect;
      },
    );
    const entries = vi
      .spyOn(window.performance, "getEntriesByType")
      .mockImplementation((type) =>
        type === "navigation"
          ? ([{ startTime: 0, duration: 90 }] as unknown as PerformanceEntryList)
          : [],
      );
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    const records = (index: number) => {
      const init = (fetch.mock.calls[index] as unknown as [string, RequestInit])[1];
      return (JSON.parse(String(init.body)) as { records: Array<Record<string, unknown>> }).records;
    };
    // A listener of the test's own keeps vitest from failing on the dispatched errors.
    const swallow = (event: Event) => event.preventDefault();
    window.addEventListener("error", swallow);
    try {
      const telemetry = startTelemetry();
      const list = {
        getEntries: () => [
          { name: "first-paint", startTime: 10 },
          { name: "first-contentful-paint", startTime: 40 },
        ],
      } as unknown as PerformanceObserverEntryList;
      paint(list, {} as PerformanceObserver);
      vi.advanceTimersByTime(BATCH_INTERVAL_MS);
      expect(records(0)).toEqual([
        expect.objectContaining({ type: "page_load", duration_ms: 90, fcp_ms: 40 }),
      ]);

      const call = telemetry.apiCall("GET", "/api/tests");
      expect(call.traceparent).not.toContain("0".repeat(16));
      call.done(200);
      document.dispatchEvent(new Event("visibilitychange"));
      expect(records(1)).toEqual([expect.objectContaining({ type: "api" })]);

      window.dispatchEvent(new ErrorEvent("error", { error: new RangeError("x") }));
      window.dispatchEvent(new Event("pagehide"));
      expect(records(2)).toEqual([expect.objectContaining({ error_type: "RangeError" })]);

      telemetry.stop();
      expect(disconnect).toHaveBeenCalledTimes(1);
      window.dispatchEvent(new ErrorEvent("error", { error: new RangeError("x") }));
      window.dispatchEvent(new Event("pagehide"));
      vi.advanceTimersByTime(BATCH_INTERVAL_MS);
      expect(fetch).toHaveBeenCalledTimes(3);
    } finally {
      window.removeEventListener("error", swallow);
      entries.mockRestore();
      visibility.mockRestore();
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });
});

function bodiesOf(h: Harness): Array<{ records: Array<Record<string, unknown>> }> {
  return h.fetch.mock.calls.map((call) => {
    const init = (call as unknown as [string, RequestInit])[1];
    return JSON.parse(String(init.body)) as { records: Array<Record<string, unknown>> };
  });
}

function initialHeaders(init: RequestInit): Record<string, string> {
  return init.headers as Record<string, string>;
}
