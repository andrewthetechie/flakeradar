// Builders and the fetch stub the auth tests share, in the shape App.test.tsx
// established: stub fetch by URL prefix (order matters — put the more specific
// prefix first), record every URL, answer anything unmatched with `{}`. The
// builders mirror the wire shapes of auth/api.ts so a test names only the
// fields its assertions care about.
import { vi } from "vitest";
import type { AuthState, Me } from "../auth/api";

/** A signed-in user with every field neutral; overrides name what matters. */
export function aMe(overrides: Partial<Me> = {}): Me {
  return {
    id: 1,
    username: "ada",
    access_level: "write",
    all_repos: true,
    repos: [],
    must_change_password: false,
    totp_enabled: false,
    ...overrides,
  };
}

/** The /api/auth/state answer for a signed-in user. */
export function anAuthState(overrides: Partial<AuthState> = {}): AuthState {
  return {
    setup_required: false,
    user: aMe(),
    totp_available: true,
    captcha_available: true,
    warnings: [],
    ...overrides,
  };
}

const json = (status = 200, body: unknown = {}, headers?: Record<string, string>) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...headers },
  });

/**
 * Stubs fetch to answer by URL prefix, in order, and records every URL. The
 * reply returns a fresh Response each call. Unmatched URLs answer `{}`
 * (and are still recorded, so an assertion on the calls can catch one).
 */
export function stubAuthFetch(
  routes: Array<[prefix: string, reply: () => Response | Promise<Response>]>,
): string[] {
  const urls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string) => {
      urls.push(url);
      for (const [prefix, reply] of routes) if (url.startsWith(prefix)) return reply();
      return json(200, {});
    }),
  );
  return urls;
}

export const jsonResponse = json;
