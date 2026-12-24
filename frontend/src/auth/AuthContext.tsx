// The signed-in state the whole UI reads, held by the shell (Root.tsx) and
// consumed through useAuth(). The context is null only when a component renders
// without the shell. App.tsx treats that null as no write access, so a missing
// provider cannot show write controls. The shell always provides it.
import { createContext, useContext } from "react";
import type { AuthState, Me, ProviderLoginOut } from "./api";

/** What the shell hands the pages: the state call's answer, plus the two moves
 *  pages ask for. */
export interface AuthInfo {
  /** The signed-in user; the shell renders no signed-in page without one. */
  me: Me;
  /** Whether the server offers 2FA at all (an encryption key is configured). */
  totpAvailable: boolean;
  /** Whether the server serves ALTCHA challenges. */
  captchaAvailable: boolean;
  /** The provider login button, or null when provider login is off. */
  provider: ProviderLoginOut | null;
  /** Admin-only warnings from the state call. */
  warnings: NonNullable<AuthState["warnings"]>;
  /** Re-reads /api/auth/state: after a login step, a password change, a 2FA
   *  change — anything that moves a field of `me`. */
  refresh: () => Promise<void>;
  /** Ends the session, drops the user, and lands on /login. */
  signOut: () => Promise<void>;
}

export const AuthContext = createContext<AuthInfo | null>(null);

/** For pages the shell only renders signed in. A missing provider is a test
 *  wiring mistake — the shell never renders these pages without one. */
export function useAuth(): AuthInfo {
  const auth = useContext(AuthContext);
  if (!auth) throw new Error("useAuth outside the shell");
  return auth;
}

/** The dashboard's read: null only in tests that render it without the shell. */
export function useAuthOrNull(): AuthInfo | null {
  return useContext(AuthContext);
}
