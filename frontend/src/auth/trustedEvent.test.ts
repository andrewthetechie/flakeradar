import { describe, expect, it } from "vitest";
import { isTrustedEvent } from "./trustedEvent";

describe("isTrustedEvent", () => {
  it("reads the browser's isTrusted flag", () => {
    expect(isTrustedEvent({ isTrusted: true } as Event)).toBe(true);
    expect(isTrustedEvent({ isTrusted: false } as Event)).toBe(false);
  });
});
