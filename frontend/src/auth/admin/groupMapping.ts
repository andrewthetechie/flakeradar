// The Group mapping page's pure words and rule checks: what makes a rule
// invalid, what the preview counts say, and what the save dialog warns.
import type { GroupMappingPreview, GroupMappingRule } from "../adminApi";

/** The browser checks the same rule fields the server refuses with 422. */
export const GROUP_HELP = "Only the provider's administrators may change this group.";

export const GROUP_MAPPING_INTRO =
  "A Group mapping rule turns a group from the identity provider into an Access level and a Scope for Federated Users. When someone signs in through the provider, FlakeRadar applies the matching rules. With no rules, an admin sets each Federated User's Access level and Scope by hand, and a provider login creates no User.";

/** Why one group name cannot be saved, or null when it is valid. */
export function groupProblem(group: string, otherGroups: readonly string[]): string | null {
  if (group === "" || group.trim() === "") return "Enter a group name.";
  if (group !== group.trim()) return "Remove spaces at the start or end of the group name.";
  if (Array.from(group).length > 255) return "Use 255 characters or fewer for the group name.";
  if (/\p{Cc}/u.test(group)) return "Remove control characters from the group name.";
  if (otherGroups.includes(group)) return "This group already has a rule.";
  return null;
}

/** Why one rule cannot be saved, or null when it is valid. */
export function ruleProblem(rule: GroupMappingRule): string | null {
  const name = groupProblem(rule.group, []);
  if (name !== null) return name;
  if (rule.access_level === "admin") {
    return rule.all_repos && rule.repos.length === 0
      ? null
      : "An admin rule always has all Repos and no Repo list.";
  }
  if (rule.all_repos && rule.repos.length > 0) return "Choose all Repos or a Repo list, not both.";
  if (!rule.all_repos && rule.repos.length === 0)
    return "Choose all Repos or add at least one Repo.";
  return null;
}

/** Whether every rule is valid and each group name appears once. */
export function rulesAreValid(rules: readonly GroupMappingRule[]): boolean {
  const seen = new Set<string>();
  for (const rule of rules) {
    if (ruleProblem(rule) !== null || seen.has(rule.group)) return false;
    seen.add(rule.group);
  }
  return true;
}

/** The four preview and saved-count sentences, in the page's order. */
export function countLines(counts: {
  gain: number;
  lose: number;
  change: number;
  unknown_groups: number;
}): string[] {
  return [
    `${counts.gain} Users gain access.`,
    `${counts.lose} Users lose access completely.`,
    `${counts.change} Users get less or different access.`,
    `${counts.unknown_groups} Users have unknown groups and keep their access until their next login.`,
  ];
}

/** The sentences the confirmation dialog shows before Save. */
export function confirmationLines(preview: GroupMappingPreview): string[] {
  const lines = [
    `After this save, ${preview.admins_after} admins can sign in: ${preview.admins_local} local, ${preview.admins_after - preview.admins_local} through the provider.`,
  ];
  if (preview.admins_local === 0) {
    lines.push(
      "No local admin exists. When the provider is down or sends no groups, nobody can sign in as admin.",
    );
  }
  if (preview.admins_unknown_groups > 0) {
    lines.push(
      `${preview.admins_unknown_groups} admins have unknown groups and cannot sign in until the provider sends groups.`,
    );
  }
  if (preview.lose > 0) {
    lines.push(`${preview.lose} Users must sign in again; their MCP connections end.`);
  }
  if (preview.actor_loses_access) {
    lines.push(
      "This save ends your own session and MCP connections. You must sign in again through the provider.",
    );
  }
  if (preview.admins_after === 0) {
    lines.push(
      "This save leaves no admin who can sign in. Add an admin rule or a local admin first.",
    );
  }
  return lines;
}
