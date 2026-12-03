import { describe, expect, it } from "vitest";
import { daysUntil, formatDay, formatScore, formatWhen, isAcknowledged, reportAge } from "./format";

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
});

describe("formatDay", () => {
  it("spells the short date at an explicit locale", () => {
    expect(formatDay("2026-01-05T09:07:00Z", "en-US")).toBe("Jan 5");
  });

  it("falls back to the runtime locale", () => {
    expect(formatDay("2026-01-05T09:07:00Z")).toContain("5");
  });
});
