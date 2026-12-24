// The auth contract with the Rust backend (issue 430, contract.md). Every type
// mirrors a wire shape; every fetcher throws `ApiRequestError` carrying the
// server's `{"detail": ...}` message, so the pages show the server's own words.
//
// Two request styles, on purpose:
//  - `request` (below) feeds every signed-in call. A 401 it sees is a session
//    that died mid-use, so it calls the module's unauthorized hook — the shell
//    registers a redirect to /login with the current path as the return target —
//    and then throws.
//  - `login`/`loginTotp` use their own `postLoginJson`: their 401s are the
//    login flow's ordinary answers (wrong password, captcha now required), never
//    a lost session, so they parse the body and hand it to the page as a value.
//    Nothing here reads the body twice (a consumed body reads as empty).

export type AccessLevel = "read" | "write" | "admin";

/** How a User signs in to FlakeRadar. */
export type LoginMethod = "local" | "federated";

/** The signed-in user the API answers with (`Me` in the contract). */
export interface Me {
  id: number;
  username: string;
  access_level: AccessLevel;
  all_repos: boolean;
  repos: string[];
  must_change_password: boolean;
  totp_enabled: boolean;
  login_method: LoginMethod;
}

export type AuthWarning =
  | { code: "totp_key_unreadable"; affected: number }
  | { code: "tracker_failing"; trackers: string[] }
  | { code: "no_local_admin"; affected: number };

/** The provider login button, when an identity provider is configured. */
export interface ProviderLoginOut {
  button_label: string;
}

/** GET /api/auth/state — the page's first call, open and unauthenticated. */
export interface AuthState {
  setup_required: boolean;
  user: Me | null;
  totp_available: boolean;
  captcha_available: boolean;
  /** The provider login button, or null when provider login is off. */
  provider?: ProviderLoginOut | null;
  /** Whether the dashboard sends its telemetry records for this User. */
  telemetry?: boolean;
  /** Admins only; absent otherwise. */
  warnings?: AuthWarning[];
}

/** One entry of a 422 `detail` list (`ValidationIssue` in the contract). */
interface ValidationIssue {
  type?: string;
  loc?: Array<string | number>;
  msg?: string;
}

/** `{"detail": "..."}` is the error shape today; a 422 carries a list of
 *  issues; `code` carries the machine tag (`password_change_required`) some
 *  403s add. */
interface ErrorBody {
  detail?: string | ValidationIssue[];
  code?: string;
}

/** A failed request that carries the server's detail: pages render `detail`
 *  rather than the `"<url> -> <status>"` wording the dashboard's ApiError uses. */
export class ApiRequestError extends Error {
  constructor(
    readonly status: number,
    readonly detail: string,
    /** The machine tag, when the body carried one (`password_change_required`). */
    readonly code?: string,
  ) {
    super(detail);
    this.name = "ApiRequestError";
  }
}

// The 401 witness lives in the lowest-level module (../api) so the dashboard's
// own fetchers reach it too; this module re-exports the setter for the shell.
import {
  setUnauthorizedHandler as setSharedUnauthorizedHandler,
  witnessUnauthorized,
} from "../api";
export const setUnauthorizedHandler = setSharedUnauthorizedHandler;
import { routeTemplate, tracedFetch } from "../telemetry/hook";

async function parseBody(resp: Response): Promise<ErrorBody | null> {
  try {
    return (await resp.json()) as ErrorBody;
  } catch {
    // Non-JSON error body (a proxy page, an empty 500): the status is the message.
    return null;
  }
}

/** The server's readable sentence: a hand-written `detail`, or a 422 issue
 *  list folded into one line, each issue prefixed by its location. Null when
 *  the body carried neither. */
function readableDetail(detail: ErrorBody["detail"]): string | null {
  if (typeof detail === "string") return detail === "" ? null : detail;
  if (!Array.isArray(detail)) return null;
  const parts = detail
    .map((issue) => {
      if (typeof issue === "string") return issue;
      if (!issue || typeof issue !== "object") return "";
      const msg = typeof issue.msg === "string" ? issue.msg : "";
      const loc = Array.isArray(issue.loc) ? issue.loc.join(".") : "";
      if (msg && loc) return `${loc}: ${msg}`;
      return msg || loc;
    })
    .filter((part) => part !== "");
  return parts.length > 0 ? parts.join("; ") : null;
}

function detailOf(url: string, status: number, body: ErrorBody | null): string {
  return readableDetail(body?.detail) ?? `${url.split("?")[0]} -> ${status}`;
}

/** One JSON request of the signed-in API: 2xx answers parsed (204 → undefined),
 *  a 401 calls the unauthorized hook first, any failure throws ApiRequestError. */
export async function request<T>(
  method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
  url: string,
  body?: unknown,
): Promise<T | undefined> {
  const resp = await tracedFetch(routeTemplate(url), url, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (resp.ok) {
    if (resp.status === 204) return undefined;
    const type = resp.headers.get("Content-Type") ?? "";
    if (!type.includes("json")) return undefined;
    return (await resp.json()) as T;
  }
  if (resp.status === 401) witnessUnauthorized();
  const parsed = await parseBody(resp);
  throw new ApiRequestError(resp.status, detailOf(url, resp.status, parsed), parsed?.code);
}

export const fetchAuthState = () =>
  request<AuthState>("GET", "/api/auth/state") as Promise<AuthState>;

// --- Login (its own request style; see the file comment) -------------------

/** What one login step came back as. The union is the page's whole branch table:
 *  `invalid` renders the detail (and the captcha when asked), `rate_limited`
 *  starts the wait. A 401 here is a wrong password, not a lost session. */
export type LoginOutcome =
  | { kind: "ok"; user: Me }
  | { kind: "totp_required"; ticket: string }
  | { kind: "invalid"; detail: string; captchaRequired: boolean }
  | { kind: "rate_limited"; retryAfterSeconds: number };

function retryAfterSeconds(resp: Response): number {
  const raw = Number(resp.headers.get("Retry-After"));
  return Number.isFinite(raw) && raw >= 0 ? raw : 0;
}

async function postLoginJson(url: string, body: unknown): Promise<LoginOutcome> {
  const resp = await tracedFetch(routeTemplate(url), url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (resp.ok) {
    const data = (await resp.json()) as { status: string; user?: Me; ticket?: string };
    return data.status === "ok" && data.user
      ? { kind: "ok", user: data.user }
      : { kind: "totp_required", ticket: data.ticket ?? "" };
  }
  const parsed = await parseBody(resp);
  if (resp.status === 429)
    return { kind: "rate_limited", retryAfterSeconds: retryAfterSeconds(resp) };
  return {
    kind: "invalid",
    detail: detailOf(url, resp.status, parsed),
    captchaRequired: (parsed as { captcha_required?: boolean } | null)?.captcha_required === true,
  };
}

/** POST /api/auth/login {username, password, captcha?}. `captcha` is the solved
 *  ALTCHA payload string, sent only when the widget produced one. */
export function login(username: string, password: string, captcha?: string): Promise<LoginOutcome> {
  return postLoginJson("/api/auth/login", {
    username,
    password,
    ...(captcha === undefined ? {} : { captcha }),
  });
}

/** POST /api/auth/login/totp — a TOTP code or a recovery code, under the ticket
 *  the password step handed out. */
export function loginTotp(
  ticket: string,
  answer: { code?: string; recovery_code?: string },
): Promise<LoginOutcome> {
  return postLoginJson("/api/auth/login/totp", { ticket, ...answer });
}

/** POST /api/auth/logout — 204; the caller then re-reads /api/auth/state. */
export const logout = () => request<void>("POST", "/api/auth/logout");

// --- Provider login and single-use links (issue 432) -----------------------

/** What POST /api/auth/link answers for a live single-use link. */
export type LinkPreviewOutcome =
  | { kind: "ok"; username: string }
  | { kind: "invalid"; detail: string }
  | { kind: "rate_limited"; retryAfterSeconds: number };

/** POST /api/auth/link {token} — names the User a live link belongs to without
 *  consuming it. The secret travels only in the body, never in a URL. */
export async function previewLink(token: string): Promise<LinkPreviewOutcome> {
  const url = "/api/auth/link";
  const resp = await tracedFetch(routeTemplate(url), url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ token }),
  });
  if (resp.ok) {
    const data = (await resp.json()) as { username: string };
    return { kind: "ok", username: data.username };
  }
  if (resp.status === 429) {
    return { kind: "rate_limited", retryAfterSeconds: retryAfterSeconds(resp) };
  }
  const parsed = await parseBody(resp);
  return { kind: "invalid", detail: detailOf("/api/auth/link", resp.status, parsed) };
}

/** What POST /api/auth/oidc/start answers. */
export type ProviderStartOutcome =
  | { kind: "ok"; authorizeUrl: string }
  | { kind: "rate_limited"; retryAfterSeconds: number }
  | { kind: "failed"; status: number; detail: string };

/** POST /api/auth/oidc/start {next, link?} — starts a provider login. The link
 *  secret stays in the JSON body; only the provider URL comes back. */
export async function startProviderLogin(
  next: string,
  link: string | null = null,
): Promise<ProviderStartOutcome> {
  const body: { next: string; link?: string } = { next };
  if (link !== null) body.link = link;
  const url = "/api/auth/oidc/start";
  const resp = await tracedFetch(routeTemplate(url), url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (resp.ok) {
    const data = (await resp.json()) as { authorize_url: string };
    return { kind: "ok", authorizeUrl: data.authorize_url };
  }
  if (resp.status === 429) {
    return { kind: "rate_limited", retryAfterSeconds: retryAfterSeconds(resp) };
  }
  const parsed = await parseBody(resp);
  return {
    kind: "failed",
    status: resp.status,
    detail: detailOf("/api/auth/oidc/start", resp.status, parsed),
  };
}

// --- Account ---------------------------------------------------------------

export interface TotpSetup {
  secret: string;
  otpauth_uri: string;
  /** The QR code as a self-contained SVG document; the page shows it as an
   *  img data URI and never as raw HTML. */
  qr_svg: string;
}

export const startTotp = (currentPassword: string) =>
  request<TotpSetup>("POST", "/api/account/totp/start", {
    current_password: currentPassword,
  }) as Promise<TotpSetup>;

/** 200 {recovery_codes:[10]} — shown once. */
export const confirmTotp = (code: string) =>
  request<{ recovery_codes: string[] }>("POST", "/api/account/totp/confirm", {
    code,
  }) as Promise<{ recovery_codes: string[] }>;

export const disableTotp = (currentPassword: string) =>
  request<void>("POST", "/api/account/totp/disable", { current_password: currentPassword });

/** 204; every other session of this user ends too. */
export const changePassword = (currentPassword: string, newPassword: string) =>
  request<void>("POST", "/api/account/password", {
    current_password: currentPassword,
    new_password: newPassword,
  });

export interface SessionInfo {
  id: number;
  created_at: string;
  last_seen_at: string;
  ip: string | null;
  user_agent: string | null;
  current: boolean;
}

export const fetchSessions = () =>
  request<{ items: SessionInfo[] }>("GET", "/api/account/sessions") as Promise<{
    items: SessionInfo[];
  }>;

export const endSession = (id: number) => request<void>("DELETE", `/api/account/sessions/${id}`);

// --- Own activity ----------------------------------------------------------

/** One audit entry, the shape /api/admin/audit answers with too (`audit.ts`). */
export interface AuditEvent {
  id: number;
  at: string;
  caller_kind: "user" | "api_token" | "cli" | "system" | "anonymous";
  caller_id: number | null;
  caller_name: string;
  client_name: string | null;
  secret_id: number | null;
  action: string;
  repo: string | null;
  target: string | null;
  outcome: "ok" | "denied" | "failed";
  ip: string | null;
  detail: Record<string, unknown> | null;
}

export interface EventPage {
  items: AuditEvent[];
  total: number;
}

/** The user's own login and MCP audit entries. */
export const fetchActivity = (limit: number, offset: number) =>
  request<EventPage>(
    "GET",
    `/api/account/activity?limit=${limit}&offset=${offset}`,
  ) as Promise<EventPage>;

// --- MCP sign-in (PR 3) ----------------------------------------------------

/** GET /api/oauth/authorize?<the client's query>, with the user session. The
 *  400 (a bad or expired request) and the 404 (MCP sign-in unavailable — no
 *  usable PUBLIC_URL) are answers the page shows, not errors it throws, so
 *  this fetcher resolves all three shapes. */
export type AuthorizeAnswer =
  | {
      kind: "ok";
      request_id: string;
      client: {
        name: string;
        id: string;
        uri: string | null;
        redirect_host: string;
        verified_by_metadata: boolean;
      };
      requested: "read" | "write";
      can_write: boolean;
    }
  | { kind: "invalid"; detail: string }
  | { kind: "unavailable" };

export async function fetchAuthorize(query: string): Promise<AuthorizeAnswer> {
  const url = `/api/oauth/authorize${query ? `?${query}` : ""}`;
  const resp = await tracedFetch(routeTemplate(url), url);
  if (resp.ok) {
    // The wire carries no discriminator: a 200 IS the ok shape.
    const data = (await resp.json()) as Omit<Extract<AuthorizeAnswer, { kind: "ok" }>, "kind">;
    return { kind: "ok", ...data };
  }
  if (resp.status === 404) return { kind: "unavailable" };
  if (resp.status === 401) witnessUnauthorized();
  const parsed = await parseBody(resp);
  return {
    kind: "invalid",
    detail: readableDetail(parsed?.detail) ?? "The sign-in request is not valid.",
  };
}

/** POST /api/oauth/authorize — the one-shot decision. `request_id` is
 *  single-use and session-bound, so the page sends it at most once. */
export function postAuthorizeDecision(
  requestId: string,
  decision: "approve" | "deny",
  readOnly: boolean,
): Promise<{ redirect_to: string }> {
  return request<{ redirect_to: string }>("POST", "/api/oauth/authorize", {
    request_id: requestId,
    decision,
    read_only: readOnly,
  }) as Promise<{ redirect_to: string }>;
}

/** One grant, one row: ends at disconnect, password change, disable, delete. */
export interface McpClient {
  id: number;
  client_name: string;
  read_only: boolean;
  created_at: string;
  last_used_at: string | null;
}

export const fetchMcpClients = () =>
  request<{ items: McpClient[] }>("GET", "/api/account/mcp-clients") as Promise<{
    items: McpClient[];
  }>;

export const disconnectMcpClient = (id: number) =>
  request<void>("DELETE", `/api/account/mcp-clients/${id}`);
