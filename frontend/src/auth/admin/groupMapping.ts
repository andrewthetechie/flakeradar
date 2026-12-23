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

/** The preview and saved-count sentences, with zero lines left out. */
export function countLines(counts: {
  gain: number;
  lose: number;
  change: number;
  unknown_groups: number;
}): string[] {
  const lines: string[] = [];
  if (counts.gain > 0) {
    lines.push(counts.gain === 1 ? "1 User gains access." : `${counts.gain} Users gain access.`);
  }
  if (counts.lose > 0) {
    lines.push(
      counts.lose === 1
        ? "1 User loses access completely."
        : `${counts.lose} Users lose access completely.`,
    );
  }
  if (counts.change > 0) {
    lines.push(
      counts.change === 1
        ? "1 User gets less or different access."
        : `${counts.change} Users get less or different access.`,
    );
  }
  if (counts.unknown_groups > 0) {
    lines.push(
      counts.unknown_groups === 1
        ? "1 User has not signed in through the provider since groups were set up, or it sent none. They keep their access until their next login."
        : `${counts.unknown_groups} Users have not signed in through the provider since groups were set up, or it sent none. They keep their access until their next login.`,
    );
  }
  return lines.length === 0 ? ["This changes nobody's access."] : lines;
}

/** How many admins can sign in after the save, before the dialog opens. */
export function adminCountLine(
  preview: Pick<GroupMappingPreview, "admins_after" | "admins_local">,
): string {
  const admins =
    preview.admins_after === 1
      ? "1 admin can sign in"
      : `${preview.admins_after} admins can sign in`;
  return `After this save, ${admins}: ${preview.admins_local} local, ${preview.admins_after - preview.admins_local} through the provider.`;
}

export interface ConfirmationLine {
  text: string;
  warning: boolean;
}

/** The sentences the confirmation dialog shows before Save, most serious first. */
export function confirmationLines(preview: GroupMappingPreview): ConfirmationLine[] {
  const lines: ConfirmationLine[] = [];
  if (preview.actor_loses_access) {
    lines.push({
      text: "This save ends your own session and MCP connections. You must sign in again through the provider.",
      warning: true,
    });
  }
  if (preview.admins_local === 0) {
    lines.push({
      text: "No local admin exists. When the provider is down or sends no groups, nobody can sign in as admin.",
      warning: true,
    });
  }
  if (preview.admins_after === 0) {
    lines.push({
      text: "This save leaves no admin who can sign in. Add an admin rule or a local admin first.",
      warning: true,
    });
  }
  if (preview.admins_unknown_groups > 0) {
    lines.push({
      text:
        preview.admins_unknown_groups === 1
          ? "1 admin has unknown groups and cannot sign in until the provider sends groups."
          : `${preview.admins_unknown_groups} admins have unknown groups and cannot sign in until the provider sends groups.`,
      warning: true,
    });
  }
  if (preview.lose > 0) {
    lines.push({
      text:
        preview.lose === 1
          ? "1 User loses access completely: they are signed out, their MCP connections end, and they cannot sign in until a rule matches one of their groups."
          : `${preview.lose} Users lose access completely: they are signed out, their MCP connections end, and they cannot sign in until a rule matches one of their groups.`,
      warning: true,
    });
  }
  lines.push({ text: adminCountLine(preview), warning: false });
  return lines;
}

/** Whether two rule lists say the same thing, order and Repo order ignored. */
export function sameRules(a: readonly GroupMappingRule[], b: readonly GroupMappingRule[]): boolean {
  const canonical = (rules: readonly GroupMappingRule[]) =>
    rules
      .map((rule) => ({
        group: rule.group,
        access_level: rule.access_level,
        all_repos: rule.all_repos,
        repos: rule.all_repos ? [] : [...rule.repos].sort(),
      }))
      .sort((left, right) => left.group.localeCompare(right.group));
  return JSON.stringify(canonical(a)) === JSON.stringify(canonical(b));
}
