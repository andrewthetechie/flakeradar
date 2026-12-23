// The Group mapping page's pure validation and wording helpers.
import { describe, expect, it } from "vitest";
import {
  confirmationLines,
  countLines,
  groupProblem,
  ruleProblem,
  rulesAreValid,
} from "./groupMapping";
import type { GroupMappingPreview, GroupMappingRule } from "../adminApi";

const rule = (overrides: Partial<GroupMappingRule> = {}): GroupMappingRule => ({
  group: "team-a",
  access_level: "read",
  all_repos: true,
  repos: [],
  ...overrides,
});

const preview = (overrides: Partial<GroupMappingPreview> = {}): GroupMappingPreview => ({
  gain: 1,
  lose: 0,
  change: 0,
  unknown_groups: 0,
  admins_local: 1,
  admins_after: 1,
  admins_unknown_groups: 0,
  actor_loses_access: false,
  ...overrides,
});

describe("groupProblem", () => {
  it("names each refused group text", () => {
    expect(groupProblem("", [])).toBe("Enter a group name.");
    expect(groupProblem("   ", [])).toBe("Enter a group name.");
    expect(groupProblem(" team-a", [])).toBe(
      "Remove spaces at the start or end of the group name.",
    );
    expect(groupProblem("team-a ", [])).toBe(
      "Remove spaces at the start or end of the group name.",
    );
    expect(groupProblem("a".repeat(256), [])).toBe(
      "Use 255 characters or fewer for the group name.",
    );
    expect(groupProblem("team\u0007a", [])).toBe("Remove control characters from the group name.");
    expect(groupProblem("team-a", ["team-a"])).toBe("This group already has a rule.");
    expect(groupProblem("a".repeat(255), [])).toBeNull();
    expect(groupProblem("team-a", ["team-b"])).toBeNull();
  });
});

describe("ruleProblem and rulesAreValid", () => {
  it("accepts each valid rule shape", () => {
    expect(ruleProblem(rule())).toBeNull();
    expect(ruleProblem(rule({ access_level: "admin" }))).toBeNull();
    expect(ruleProblem(rule({ all_repos: false, repos: ["acme/web"] }))).toBeNull();
    expect(rulesAreValid([rule(), rule({ group: "team-b", access_level: "write" })])).toBe(true);
    expect(rulesAreValid([])).toBe(true);
  });

  it("refuses an invalid group, admin shape, contradicting Scope or empty Scope", () => {
    expect(ruleProblem(rule({ group: "" }))).toBe("Enter a group name.");
    expect(ruleProblem(rule({ access_level: "admin", all_repos: false }))).toBe(
      "An admin rule always has all Repos and no Repo list.",
    );
    expect(ruleProblem(rule({ access_level: "admin", repos: ["acme/web"] }))).toBe(
      "An admin rule always has all Repos and no Repo list.",
    );
    expect(ruleProblem(rule({ all_repos: true, repos: ["acme/web"] }))).toBe(
      "Choose all Repos or a Repo list, not both.",
    );
    expect(ruleProblem(rule({ all_repos: false, repos: [] }))).toBe(
      "Choose all Repos or add at least one Repo.",
    );
    expect(rulesAreValid([rule({ group: " " })])).toBe(false);
    expect(rulesAreValid([rule(), rule()])).toBe(false);
  });
});

describe("countLines and confirmationLines", () => {
  it("writes all four preview counts", () => {
    expect(countLines({ gain: 2, lose: 1, change: 3, unknown_groups: 4 })).toEqual([
      "2 Users gain access.",
      "1 Users lose access completely.",
      "3 Users get less or different access.",
      "4 Users have unknown groups and keep their access until their next login.",
    ]);
  });

  it("writes only the admin line when nothing else warns", () => {
    expect(confirmationLines(preview())).toEqual([
      "After this save, 1 admins can sign in: 1 local, 0 through the provider.",
    ]);
  });

  it("writes every warning when all apply, including no admin after the save", () => {
    expect(
      confirmationLines(
        preview({
          lose: 2,
          admins_local: 0,
          admins_after: 0,
          admins_unknown_groups: 1,
          actor_loses_access: true,
        }),
      ),
    ).toEqual([
      "After this save, 0 admins can sign in: 0 local, 0 through the provider.",
      "No local admin exists. When the provider is down or sends no groups, nobody can sign in as admin.",
      "1 admins have unknown groups and cannot sign in until the provider sends groups.",
      "2 Users must sign in again; their MCP connections end.",
      "This save ends your own session and MCP connections. You must sign in again through the provider.",
      "This save leaves no admin who can sign in. Add an admin rule or a local admin first.",
    ]);
  });
});
