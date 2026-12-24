// The admin API (issue 430 contract): Users, API tokens, the Audit log, and the
// two Repo/Project deletes docs/api.md records. Every fetcher throws
// `ApiRequestError` with the server's detail; a 401 has already reached the
// shell's unauthorized hook by the time the page sees the throw.

import { request, type AccessLevel, type EventPage, type LoginMethod } from "./api";
import type { TrackerKind } from "../api";

// --- Users -----------------------------------------------------------------

/** One row of GET /api/admin/users. The contract pins the create/patch bodies
 *  and `Me`; the list item carries the same user fields plus the admin columns. */
export interface AdminUser {
  id: number;
  username: string;
  access_level: AccessLevel;
  all_repos: boolean;
  repos: string[];
  must_change_password: boolean;
  totp_enabled: boolean;
  /** Wrong codes blocked further ones; a recovery code or a 2FA reset signs in. */
  second_factor_blocked: boolean;
  disabled_at: string | null;
  created_at: string;
  /** The primary spelling; `created_by` covers a server that omits the suffix.
   *  Either can be null for a User the CLI created without a named creator. */
  created_by_name?: string | null;
  created_by?: string | null;
  last_login_at: string | null;
  login_method: LoginMethod;
  last_provider_login_at: string | null;
  provider_groups: string[] | null;
  link_expires_at: string | null;
}

/** The creator's name, whichever of the two spellings the server sent. */
export const createdBy = (user: AdminUser): string => {
  const primary = user.created_by_name?.trim();
  if (primary) return primary;
  return user.created_by?.trim() ?? "";
};

export interface UserPage {
  items: AdminUser[];
  total: number;
}

export interface NewUser {
  username: string;
  /** A missing password creates a Federated User waiting for a link. */
  password?: string;
  access_level: AccessLevel;
  all_repos: boolean;
  repos: string[];
}

export const fetchUsers = (limit: number, offset: number) =>
  request<UserPage>("GET", `/api/admin/users?limit=${limit}&offset=${offset}`) as Promise<UserPage>;

export const createUser = (user: NewUser) =>
  request<AdminUser>("POST", "/api/admin/users", user) as Promise<AdminUser>;

export interface UserPatch {
  access_level?: AccessLevel;
  all_repos?: boolean;
  repos?: string[];
}

export const updateUser = (id: number, patch: UserPatch) =>
  request<AdminUser>("PATCH", `/api/admin/users/${id}`, patch) as Promise<AdminUser>;

export const deleteUser = (id: number) => request<void>("DELETE", `/api/admin/users/${id}`);

export const disableUser = (id: number) => request<void>("POST", `/api/admin/users/${id}/disable`);

export const enableUser = (id: number) => request<void>("POST", `/api/admin/users/${id}/enable`);

export const adminSetPassword = (id: number, newPassword: string) =>
  request<void>("POST", `/api/admin/users/${id}/password`, { new_password: newPassword });

export const adminResetTotp = (id: number) =>
  request<void>("POST", `/api/admin/users/${id}/totp/reset`);

/** A single-use sign-in link: the URL carries the secret and shows once. */
export interface UserLink {
  url: string;
  expires_at: string;
}

export const createUserLink = (id: number) =>
  request<UserLink>("POST", `/api/admin/users/${id}/link`) as Promise<UserLink>;

export const cancelUserLink = (id: number) =>
  request<void>("DELETE", `/api/admin/users/${id}/link`);

// --- API tokens ------------------------------------------------------------

/** One secret of a token: the UI only ever sees the last four characters. */
export interface TokenSecret {
  id: number;
  hint: string;
  created_at: string;
  valid_until: string | null;
  last_used_at: string | null;
}

export type TokenStatus = "active" | "expiring" | "expired" | "revoked";

export interface ApiToken {
  id: number;
  name: string;
  access_level: "read" | "write";
  all_repos: boolean;
  repos: string[];
  created_at: string;
  created_by: string;
  expires_at: string | null;
  revoked_at: string | null;
  status: TokenStatus;
  secrets: TokenSecret[];
}

export interface TokenPage {
  items: ApiToken[];
  total: number;
}

export interface NewToken {
  name: string;
  access_level: "read" | "write";
  all_repos: boolean;
  repos: string[];
  expires_at: string | null;
}

/** Create and rotate answer `{token, secret}` once: the secret is shown a
 *  single time and stored only as a hash server-side. */
export interface TokenIssued {
  token: ApiToken;
  secret: string;
}

export const fetchTokens = (limit: number, offset: number) =>
  request<TokenPage>(
    "GET",
    `/api/admin/tokens?limit=${limit}&offset=${offset}`,
  ) as Promise<TokenPage>;

export const createToken = (token: NewToken) =>
  request<TokenIssued>("POST", "/api/admin/tokens", token) as Promise<TokenIssued>;

export interface TokenPatch {
  name?: string;
  access_level?: "read" | "write";
  all_repos?: boolean;
  repos?: string[];
  expires_at?: string | null;
}

export const updateToken = (id: number, patch: TokenPatch) =>
  request<ApiToken>("PATCH", `/api/admin/tokens/${id}`, patch) as Promise<ApiToken>;

export const rotateToken = (id: number, overlapSeconds: number) =>
  request<TokenIssued>("POST", `/api/admin/tokens/${id}/rotate`, {
    overlap_seconds: overlapSeconds,
  }) as Promise<TokenIssued>;

export const revokeToken = (id: number) => request<void>("POST", `/api/admin/tokens/${id}/revoke`);

// --- Audit log -------------------------------------------------------------

export interface AuditQuery {
  caller_kind: string | null;
  caller_id: number | null;
  repo: string | null;
  action: string | null;
  outcome: string | null;
  /** ISO date (YYYY-MM-DD), the endpoint's `from`/`to`. */
  from: string | null;
  to: string | null;
}

/** The filters as the endpoint's query string, without limit/offset. */
export function auditFilterParams(q: AuditQuery): URLSearchParams {
  const params = new URLSearchParams();
  if (q.caller_kind) params.set("caller_kind", q.caller_kind);
  if (q.caller_id != null) params.set("caller_id", String(q.caller_id));
  if (q.repo) params.set("repo", q.repo);
  if (q.action) params.set("action", q.action);
  if (q.outcome) params.set("outcome", q.outcome);
  if (q.from) params.set("from", q.from);
  if (q.to) params.set("to", q.to);
  return params;
}

export function fetchAudit(q: AuditQuery, limit: number, offset: number): Promise<EventPage> {
  const params = auditFilterParams(q);
  params.set("limit", String(limit));
  params.set("offset", String(offset));
  const query = params.toString();
  return request<EventPage>("GET", `/api/admin/audit?${query}`) as Promise<EventPage>;
}

/** One line of the reads tab: a day's read count for one Caller and action. */
export interface AuditReadCount {
  day: string;
  caller_kind: string;
  caller_id: number | null;
  caller_name: string;
  client_name: string | null;
  secret_id: number | null;
  /** Null means a list across the Scope. */
  repo: string | null;
  action: string;
  count: number;
}

export interface AuditReadsPage {
  items: AuditReadCount[];
  total: number;
}

export function fetchAuditReads(
  q: AuditQuery,
  limit: number,
  offset: number,
): Promise<AuditReadsPage> {
  const params = auditFilterParams(q);
  params.set("limit", String(limit));
  params.set("offset", String(offset));
  const query = params.toString();
  return request<AuditReadsPage>(
    "GET",
    `/api/admin/audit/reads?${query}`,
  ) as Promise<AuditReadsPage>;
}

/** The CSV export link (a plain href, the browser downloads it). Cells starting
 *  with = + - @ are escaped server-side. */
export function auditCsvUrl(q: AuditQuery): string {
  const params = auditFilterParams(q);
  const query = params.toString();
  return `/api/admin/audit.csv${query ? `?${query}` : ""}`;
}

// --- Group mapping (issue 432 PR 2) ----------------------------------------

/** One rule: one provider group name, an Access level and a Scope. An admin
 *  rule always has all Repos and an empty Repo list. */
export interface GroupMappingRule {
  group: string;
  access_level: AccessLevel;
  all_repos: boolean;
  repos: string[];
}

/** GET /api/admin/group-mappings. */
export interface GroupMappingList {
  rules: GroupMappingRule[];
}

/** What saving these rules would do to Users and admins. */
export interface GroupMappingPreview {
  gain: number;
  lose: number;
  change: number;
  unknown_groups: number;
  admins_local: number;
  admins_after: number;
  admins_unknown_groups: number;
  actor_loses_access: boolean;
}

/** What a save applied, with the saved rules. */
export interface GroupMappingSave {
  rules: GroupMappingRule[];
  gain: number;
  lose: number;
  change: number;
  unknown_groups: number;
}

/** PUT /api/admin/group-mappings: the rules, the preview the admin confirmed,
 *  and the rule list the page started from. */
export interface GroupMappingUpdate {
  rules: GroupMappingRule[];
  expected: GroupMappingPreview;
  expected_before: GroupMappingRule[];
}

export const fetchGroupMappings = () =>
  request<GroupMappingList>("GET", "/api/admin/group-mappings") as Promise<GroupMappingList>;

export const previewGroupMappings = (rules: GroupMappingRule[]) =>
  request<GroupMappingPreview>("POST", "/api/admin/group-mappings/preview", {
    rules,
  }) as Promise<GroupMappingPreview>;

export const saveGroupMappings = (update: GroupMappingUpdate) =>
  request<GroupMappingSave>(
    "PUT",
    "/api/admin/group-mappings",
    update,
  ) as Promise<GroupMappingSave>;

// --- Repo and Project deletes (docs/api.md) --------------------------------

export interface RepoDeleteResult {
  repo: string;
  deleted: { tests: number; executions: number; jobs: number; reports: number };
  /** Every Issue link key the removed rows stored. */
  issue_keys: string[];
}

export interface ProjectDeleteResult {
  repo: string;
  project: string;
  deleted: { tests: number; executions: number; jobs: number; reports: number };
  /** Every Issue link key the removed Tests stored. */
  issue_keys: string[];
}

export const deleteRepo = (repo: string) =>
  request<RepoDeleteResult>(
    "DELETE",
    `/api/repos?repo=${encodeURIComponent(repo)}`,
  ) as Promise<RepoDeleteResult>;

export const deleteProject = (repo: string, project: string) =>
  request<ProjectDeleteResult>(
    "DELETE",
    `/api/repos/projects/${encodeURIComponent(project)}?repo=${encodeURIComponent(repo)}`,
  ) as Promise<ProjectDeleteResult>;

// --- Trackers (issue 435) --------------------------------------------------

/** One Tracker as the admin API serves it: no credential ever appears here. */
export type TrackerCredentialState = "none" | "ready" | "unreadable";

export interface TrackerInfo {
  id: number;
  name: string;
  kind: TrackerKind;
  address: string;
  issue_label: string;
  declined_label: string;
  default_destination: string | null;
  enabled: boolean;
  is_default: boolean;
  has_credential: boolean;
  link_count: number;
  assigned_repos: number;
  credential_state: TrackerCredentialState;
  last_success_at: string | null;
  last_error_at: string | null;
  last_error: string | null;
}

export interface TrackerList {
  items: TrackerInfo[];
  total: number;
}

export interface TrackerCreate {
  name: string;
  kind: TrackerKind;
  address: string;
  issue_label: string;
  declined_label: string;
  default_destination: string | null;
  enabled: boolean;
  is_default: boolean;
}

/** Only the fields that moved; a changed address or kind clears the credential
 *  server-side. `default_destination: null` clears it, absence keeps it. */
export interface TrackerPatch {
  name?: string;
  kind?: TrackerKind;
  address?: string;
  issue_label?: string;
  declined_label?: string;
  default_destination?: string | null;
  enabled?: boolean;
  is_default?: boolean;
}

export interface TrackerTest {
  ok: boolean;
  detail: string;
}

export const fetchTrackers = () =>
  request<TrackerList>("GET", "/api/admin/trackers") as Promise<TrackerList>;

export const createTracker = (tracker: TrackerCreate) =>
  request<TrackerInfo>("POST", "/api/admin/trackers", tracker) as Promise<TrackerInfo>;

export const updateTracker = (id: number, patch: TrackerPatch, confirm = false) =>
  request<TrackerInfo>(
    "PATCH",
    `/api/admin/trackers/${id}${confirm ? "?confirm=true" : ""}`,
    patch,
  ) as Promise<TrackerInfo>;

export const replaceTrackerCredential = (id: number, credential: string) =>
  request<TrackerInfo>("PUT", `/api/admin/trackers/${id}/credential`, {
    credential,
  }) as Promise<TrackerInfo>;

export const setTrackerEnabled = (id: number, enabled: boolean) =>
  request<TrackerInfo>(
    "POST",
    `/api/admin/trackers/${id}/${enabled ? "enable" : "disable"}`,
  ) as Promise<TrackerInfo>;

export const testTracker = (id: number) =>
  request<TrackerTest>("POST", `/api/admin/trackers/${id}/test`) as Promise<TrackerTest>;

export const deleteTracker = (id: number, confirm = false) =>
  request<void>("DELETE", `/api/admin/trackers/${id}${confirm ? "?confirm=true" : ""}`);

// --- Repo Tracker and Destination assignments (issue 435) ------------------

export type ForgeKind = "github" | "gitlab" | "forgejo";

export type ForgeSource = "manual" | "tracker" | "upload" | "pipeline";

export interface RepoAssignment {
  repo: string;
  use_default_tracker: boolean;
  tracker_id: number | null;
  tracker_name: string | null;
  effective_tracker_id: number | null;
  effective_tracker_name: string | null;
  effective_tracker_kind: TrackerKind | null;
  destination: string | null;
  effective_destination: string | null;
  forge_kind: ForgeKind | null;
  forge_address: string | null;
  upload_forge_kind: ForgeKind | null;
  upload_forge_address: string | null;
  effective_forge_source: ForgeSource | null;
  effective_forge_kind: ForgeKind | null;
  effective_forge_address: string | null;
}

export interface RepoAssignmentList {
  items: RepoAssignment[];
  total: number;
}

export interface RepoAssignmentChoice {
  use_default_tracker: boolean;
  tracker_id: number | null;
  destination: string | null;
  forge_kind: ForgeKind | null;
  forge_address: string | null;
  clear_upload_forge: boolean;
}

export const fetchRepoAssignments = () =>
  request<RepoAssignmentList>("GET", "/api/admin/repos") as Promise<RepoAssignmentList>;

export const assignRepo = (repo: string, choice: RepoAssignmentChoice) =>
  request<RepoAssignment>(
    "PUT",
    `/api/admin/repos/assignment?repo=${encodeURIComponent(repo)}`,
    choice,
  ) as Promise<RepoAssignment>;
