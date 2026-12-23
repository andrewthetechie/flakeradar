// The glossary spelling shared by the Tracker pages.
import { describe, expect, it } from "vitest";
import { trackerKindLabel } from "./trackerKind";

describe("trackerKindLabel", () => {
  it("spells every kind, and none when unresolved", () => {
    expect(trackerKindLabel("github")).toBe("GitHub");
    expect(trackerKindLabel("gitlab")).toBe("GitLab");
    expect(trackerKindLabel("forgejo")).toBe("Forgejo");
    expect(trackerKindLabel("plugin")).toBe("plugin");
    expect(trackerKindLabel(null)).toBe("none");
  });
});
