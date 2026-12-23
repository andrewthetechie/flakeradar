import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import jobDrawer from "./components/JobDrawer.tsx?raw";
import jobLeaderboard from "./components/JobLeaderboard.tsx?raw";
import queueIndicator from "./components/QueueIndicator.tsx?raw";
import resultCells from "./components/resultCells.tsx?raw";
import testDetail from "./components/TestDetail.tsx?raw";
import testDrawer from "./components/TestDrawer.tsx?raw";
import format from "./format.ts?raw";
import {
  daysUntil,
  formatDay,
  formatExpiry,
  formatIssueKey,
  formatScore,
  formatWhen,
  isAcknowledged,
  reportAge,
} from "./format";

describe("formatScore", () => {
  it("floors to two decimals so the number agrees with the tier", () => {
    expect(formatScore(0.2975)).toBe("0.29");
    expect(formatScore(0.3)).toBe("0.30");
    expect(formatScore(0.29)).toBe("0.29");
    expect(formatScore(1)).toBe("1.00");
    expect(formatScore(0)).toBe("0.00");
  });
});

/** One frozen reference instant for the whole clock-reading table. */
const NOW = Date.parse("2026-01-05T00:00:00Z");

/** `formatWhen` and `formatDay` render in the runtime zone, so every literal
 *  time below is written as it reads in UTC. Say so rather than inheriting the
 *  zone of whoever started Vitest: production passes no zone and keeps reading
 *  the browser's, but the suite must agree with itself anywhere. */
beforeEach(() => vi.stubEnv("TZ", "UTC"));
afterEach(() => vi.unstubAllEnvs());

describe("reportAge", () => {
  it("keeps the hour/day thresholds at the boundaries", () => {
    expect(reportAge("2026-01-04T00:30:00Z", NOW)).toBe("23 hours ago");
    expect(reportAge("2026-01-03T23:00:00Z", NOW)).toBe("1 day ago");
    expect(reportAge("2026-01-05T00:00:00Z", NOW)).toBe("1 hour ago");
  });

  it("reads the system clock when no instant is passed", () => {
    expect(reportAge("2020-01-01T00:00:00Z")).toMatch(/ago$/);
  });
});

describe("daysUntil", () => {
  it("rounds a partial day up", () => {
    const inNinePointTwoDays = NOW + 9.2 * 86_400_000;
    expect(daysUntil(new Date(inNinePointTwoDays).toISOString(), NOW)).toBe(10);
  });

  it("reads the system clock when no instant is passed", () => {
    expect(daysUntil("2999-01-01T00:00:00Z")).toBeGreaterThan(0);
  });
});

describe("isAcknowledged", () => {
  it("is false exactly at the end instant and for null", () => {
    expect(isAcknowledged("2026-01-02T00:00:00Z", Date.parse("2026-01-02T00:00:00Z"))).toBe(false);
    expect(isAcknowledged("2026-01-05T00:00:01Z", NOW)).toBe(true);
    expect(isAcknowledged(null, NOW)).toBe(false);
  });

  it("reads the system clock when no instant is passed", () => {
    expect(isAcknowledged("2999-01-01T00:00:00Z")).toBe(true);
  });
});

describe("formatWhen", () => {
  it("spells date and time at an explicit locale", () => {
    expect(formatWhen("2026-01-05T09:07:00Z", "en-US")).toBe("Jan 5, 09:07 AM");
  });

  it("falls back to the runtime locale", () => {
    expect(formatWhen("2026-01-05T09:07:00Z")).toContain("5");
  });

  it("shows a dash instead of Invalid Date for missing or bad values", () => {
    expect(formatWhen(null)).toBe("—");
    expect(formatWhen(undefined)).toBe("—");
    expect(formatWhen("not a date")).toBe("—");
  });
});

describe("formatExpiry", () => {
  const now = Date.parse("2026-01-05T00:00:00Z");

  it("leaves the year out within the current year", () => {
    expect(formatExpiry("2026-03-09T09:07:00Z", now, "en-US")).toBe("Mar 9, 09:07 AM");
  });

  it("names any other year", () => {
    expect(formatExpiry("2027-03-09T09:07:00Z", now, "en-US")).toBe("Mar 9, 2027, 09:07 AM");
  });

  it("shows a dash instead of Invalid Date for missing or bad values", () => {
    expect(formatExpiry(null)).toBe("—");
    expect(formatExpiry("not a date")).toBe("—");
  });
});

describe("formatDay", () => {
  it("spells the short date at an explicit locale", () => {
    expect(formatDay("2026-01-05T09:07:00Z", "en-US")).toBe("Jan 5");
  });

  it("falls back to the runtime locale", () => {
    expect(formatDay("2026-01-05T09:07:00Z")).toContain("5");
  });
});

/** The #112 guard, extended to the clock: what the surfaces used to spell by
 *  hand may not be spelled by hand again. StatTiles and Sparkline are absent on
 *  purpose: they format a number and slice day strings, not the clock. */
describe("no hand copies remain", () => {
  const hosts = { jobDrawer, jobLeaderboard, queueIndicator, resultCells, testDetail, testDrawer };
  const forbidden = [
    "toLocaleString",
    "toLocaleDateString",
    "3_600_000",
    "86_400_000",
    "Date.parse(until) > Date.now()",
  ];
  // The module owns each spelling; the comparison is against its `now` parameter.
  const shared = [...forbidden.slice(0, 4), "Date.parse(until) > now"];

  it("keeps every clock spelling in the format module", () => {
    for (const s of shared) {
      expect(format).toContain(s);
    }
  });

  it("leaves no copy in any host component", () => {
    for (const [name, source] of Object.entries(hosts)) {
      for (const s of forbidden) {
        expect(source, `${name} still contains ${s}`).not.toContain(s);
      }
    }
  });
});

describe("formatIssueKey", () => {
  it("prefixes a GitHub key with a hash and leaves another Tracker kind alone", () => {
    expect(
      formatIssueKey({
        tracker: "GitHub",
        tracker_kind: "github",
        key: "12",
        url: "",
        state: "open",
      }),
    ).toBe("#12");
    expect(
      formatIssueKey({
        tracker: "GitLab",
        tracker_kind: "gitlab",
        key: "12",
        url: "",
        state: "open",
      }),
    ).toBe("12");
  });
});
