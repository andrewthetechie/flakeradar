// Builders and the fetch stub the auth tests share, in the shape App.test.tsx
// established: stub fetch by URL prefix (order matters — put the more specific
// prefix first), record every URL, answer anything unmatched with `{}`. The
// builders mirror the wire shapes of auth/api.ts so a test names only the
// fields its assertions care about.
import { cleanup } from "@testing-library/react";
import { afterEach, expect, vi } from "vitest";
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
    login_method: "local",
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
    telemetry: false,
    warnings: [],
    ...overrides,
  };
}

const json = (status = 200, body: unknown = {}, headers?: Record<string, string>) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...headers },
  });

const unanswered: string[] = [];

// Registered on import, for every file that uses these stubs. It unmounts first,
// so no component is left to ask for something after the check.
afterEach(() => {
  cleanup();
  expect(unanswered.splice(0), "requests no stub answers").toEqual([]);
});

/**
 * The answer of a stub to a request it was not told about: a failed request,
 * and a failed test even when the component swallows that failure. Never a
 * success, whose made-up body the component would render.
 */
export function unmatched(url: string): Promise<Response> {
  unanswered.push(url);
  return Promise.reject(new Error(`no stub answers ${url}`));
}

/**
 * Stubs fetch to answer by URL prefix, in order, and records every URL. The
 * reply returns a fresh Response each call. An unmatched URL fails the test.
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
      return unmatched(url);
    }),
  );
  return urls;
}

export const jsonResponse = json;
