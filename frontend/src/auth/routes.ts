// The web UI's paths and the return target. There is no router: the shell
// switches on window.location.pathname, and every move between pages goes
// through `navigate`, which pushes history and wakes the path listeners the
// same popstate does. The dashboard keeps its query-string state (urlState.ts);
// the auth pages use plain paths, with `/login` carrying `?next=`.
import { useEffect, useState } from "react";

const listeners = new Set<() => void>();

/** One path change, from `navigate` or the browser's back/forward button. */
export interface Location {
  path: string;
  search: string;
}

function currentLocation(): Location {
  return { path: window.location.pathname, search: window.location.search };
}

function wake(): void {
  for (const listener of listeners) listener();
}

/**
 * Moves to `to` (a path, optionally with a query) and notifies the listeners.
 * `replace` rewrites the current history entry — used when the shell rewrites a
 * URL the user never asked for (an anonymous visit to /account becomes
 * /login?next=…), so Back returns to wherever they came from, not to the
 * rewritten intermediate.
 */
export function navigate(to: string, replace = false): void {
  if (replace) window.history.replaceState(null, "", to);
  else window.history.pushState(null, "", to);
  wake();
}

/** The current path and search, updated by `navigate` and by popstate. */
export function useLocation(): Location {
  const [loc, setLoc] = useState<Location>(currentLocation);
  useEffect(() => {
    const sync = () => setLoc(currentLocation());
    listeners.add(sync);
    window.addEventListener("popstate", sync);
    return () => {
      listeners.delete(sync);
      window.removeEventListener("popstate", sync);
    };
  }, []);
  return loc;
}

// --- Paths -----------------------------------------------------------------

/** The paths the web UI serves (PR 3 adds /oauth/authorize). */
export const UI_PATHS = [
  "/login",
  "/setup",
  "/account",
  "/admin/users",
  "/admin/group-mappings",
  "/admin/tokens",
  "/admin/trackers",
  "/admin/repos",
  "/admin/audit",
] as const;

/** The paths that only mean something signed in; the shell sends an anonymous
 *  visitor to /login with one as the return target. */
const SIGNED_IN_PATHS: readonly string[] = [
  "/account",
  "/admin/users",
  "/admin/group-mappings",
  "/admin/tokens",
  "/admin/trackers",
  "/admin/repos",
  "/admin/audit",
];

export function isSignedInPath(path: string): boolean {
  return SIGNED_IN_PATHS.includes(path);
}

/** True when the shell is already on a page that handles being signed out
 *  (/login, /setup) — the 401 hook must not loop there. */
export function isAuthPage(path: string): boolean {
  return path === "/login" || path === "/setup";
}

/**
 * The return target a `?next=` may name: a same-origin path only. The value is
 * resolved against this origin with the URL parser itself, so `\t`, `\n` and
 * backslash tricks cannot smuggle a protocol-relative or absolute URL past the
 * check — anything that does not resolve to this origin, or carries control
 * characters, falls back to "/". The result is pathname + search + hash.
 */
export function safeReturnTarget(raw: string | null | undefined): string {
  if (!raw) return "/";
  if (raw.length > 2048) return "/";
  if (raw.includes("\\")) return "/";
  // Control characters disappear inside the URL parser and can turn a path
  // into a protocol-relative URL, so they are refused before it runs. `Cc` is
  // the Unicode Control category (C0, DEL and C1).
  if (/\p{Cc}/u.test(raw)) return "/";
  try {
    const url = new URL(raw, window.location.origin);
    if (url.origin !== window.location.origin) return "/";
    const target = `${url.pathname}${url.search}${url.hash}`;
    // The URL parser collapses `.` and `..` segments, so a same-origin target
    // such as `/..//evil.example` can become `//evil.example`. Refuse it.
    if (target.startsWith("//")) return "/";
    return target;
  } catch {
    return "/";
  }
}

/** Reads and validates `?next=` out of a search string. */
export function returnTargetFrom(search: string): string {
  return safeReturnTarget(new URLSearchParams(search).get("next"));
}

/** The /login URL that returns to `target` after signing in. `"/"` needs no
 *  next — it is where login lands anyway. A provider refusal code stays in the
 *  address so a reload explains the refusal again. */
export function loginUrlFor(target: string, providerError?: string | null): string {
  const params = new URLSearchParams();
  if (target !== "/") params.set("next", target);
  if (providerError) params.set("provider_error", providerError);
  const q = params.toString();
  return q ? `/login?${q}` : "/login";
}

/** The single-use link secret in a URL fragment, or null when there is none. */
export function linkTokenFromHash(hash: string): string | null {
  const raw = new URLSearchParams(hash.startsWith("#") ? hash.slice(1) : hash).get("link");
  return raw === null || raw === "" ? null : raw;
}

/** Removes `link` from the current fragment, keeping the path, query and rest. */
export function removeLinkFromFragment(): void {
  if (window.location.hash === "") return;
  const params = new URLSearchParams(window.location.hash.slice(1));
  if (!params.has("link")) return;
  params.delete("link");
  const rest = params.toString();
  const clean = `${window.location.pathname}${window.location.search}${rest ? `#${rest}` : ""}`;
  window.history.replaceState(null, "", clean);
}

/** The current path and query as a return target: what the 401 redirect hands
 *  to /login so the user comes back to the page they were reading. */
export function currentReturnTarget(): string {
  return `${window.location.pathname}${window.location.search}`;
}
