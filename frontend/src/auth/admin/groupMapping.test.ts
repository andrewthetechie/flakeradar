// The Group mapping page's pure validation and wording helpers.
import { describe, expect, it } from "vitest";
import {
  adminCountLine,
  confirmationLines,
  countLines,
  groupProblem,
  ruleProblem,
  rulesAreValid,
  sameRules,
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

describe("countLines and adminCountLine", () => {
  it("writes singular and plural lines and leaves zero lines out", () => {
    expect(countLines({ gain: 1, lose: 1, change: 1, unknown_groups: 1 })).toEqual([
      "1 User gains access.",
      "1 User loses access completely.",
      "1 User gets less or different access.",
      "1 User has not signed in through the provider since groups were set up, or it sent none. They keep their access until their next login.",
    ]);
    expect(countLines({ gain: 2, lose: 3, change: 4, unknown_groups: 5 })).toEqual([
      "2 Users gain access.",
      "3 Users lose access completely.",
      "4 Users get less or different access.",
      "5 Users have not signed in through the provider since groups were set up, or it sent none. They keep their access until their next login.",
    ]);
    expect(countLines({ gain: 0, lose: 2, change: 0, unknown_groups: 0 })).toEqual([
      "2 Users lose access completely.",
    ]);
    expect(countLines({ gain: 0, lose: 0, change: 0, unknown_groups: 0 })).toEqual([
      "This changes nobody's access.",
    ]);
  });

  it("pluralizes the admin count line", () => {
    expect(adminCountLine(preview({ admins_local: 1, admins_after: 1 }))).toBe(
      "After this save, 1 admin can sign in: 1 local, 0 through the provider.",
    );
    expect(adminCountLine(preview({ admins_local: 0, admins_after: 2 }))).toBe(
      "After this save, 2 admins can sign in: 0 local, 2 through the provider.",
    );
  });
});

describe("confirmationLines", () => {
  it("writes only the admin line when nothing else warns", () => {
    expect(confirmationLines(preview())).toEqual([
      {
        text: "After this save, 1 admin can sign in: 1 local, 0 through the provider.",
        warning: false,
      },
    ]);
  });

  it("puts the warning lines first, in severity order, with singular wording", () => {
    expect(
      confirmationLines(
        preview({
          lose: 1,
          admins_local: 0,
          admins_after: 0,
          admins_unknown_groups: 1,
          actor_loses_access: true,
        }),
      ),
    ).toEqual([
      {
        text: "This save ends your own session and MCP connections. You must sign in again through the provider.",
        warning: true,
      },
      {
        text: "No local admin exists. When the provider is down or sends no groups, nobody can sign in as admin.",
        warning: true,
      },
      {
        text: "This save leaves no admin who can sign in. Add an admin rule or a local admin first.",
        warning: true,
      },
      {
        text: "1 admin has unknown groups and cannot sign in until the provider sends groups.",
        warning: true,
      },
      {
        text: "1 User loses access completely: they are signed out, their MCP connections end, and they cannot sign in until a rule matches one of their groups.",
        warning: true,
      },
      {
        text: "After this save, 0 admins can sign in: 0 local, 0 through the provider.",
        warning: false,
      },
    ]);
  });

  it("writes plural warning lines and the admin summary last", () => {
    expect(
      confirmationLines(
        preview({
          lose: 2,
          admins_local: 0,
          admins_after: 2,
          admins_unknown_groups: 3,
        }),
      ),
    ).toEqual([
      {
        text: "No local admin exists. When the provider is down or sends no groups, nobody can sign in as admin.",
        warning: true,
      },
      {
        text: "3 admins have unknown groups and cannot sign in until the provider sends groups.",
        warning: true,
      },
      {
        text: "2 Users lose access completely: they are signed out, their MCP connections end, and they cannot sign in until a rule matches one of their groups.",
        warning: true,
      },
      {
        text: "After this save, 2 admins can sign in: 0 local, 2 through the provider.",
        warning: false,
      },
    ]);
  });
});

describe("sameRules", () => {
  it("ignores rule order and Repo order, and treats all Repos as an empty list", () => {
    const left = [
      rule({ group: "team-b" }),
      rule({ group: "team-a", all_repos: false, repos: ["b/x", "a/y"] }),
    ];
    const right = [
      rule({ group: "team-a", all_repos: false, repos: ["a/y", "b/x"] }),
      rule({ group: "team-b" }),
    ];
    expect(sameRules(left, right)).toBe(true);
    expect(sameRules(left, [rule({ group: "team-b" })])).toBe(false);
    expect(sameRules([rule()], [rule({ all_repos: false, repos: ["acme/web"] })])).toBe(false);
  });
});
