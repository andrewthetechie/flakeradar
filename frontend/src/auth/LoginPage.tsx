// The login page: the provider button above the password form when an identity
// provider is configured, then the password step and — when the user has 2FA —
// a code or recovery code under the ticket the first step hands out. The server
// may ask for an ALTCHA proof of work after repeated failures (401 with
// captcha_required), and may slow the next attempt down (429 with Retry-After,
// counted down on the button). A single-use link (`?link=`) names its User
// before the person goes on, and the secret leaves the address bar at once.
// Focus follows the step change, and every error is announced through a
// role="alert" line.
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Centered } from "./Root";
import {
  login,
  loginTotp,
  previewLink,
  startProviderLogin,
  type LoginOutcome,
  type ProviderLoginOut,
} from "./api";
import { CaptchaField } from "./CaptchaField";
import { GENERIC_PROVIDER_ERROR, providerErrorMessage } from "./providerErrors";
import { assign, isWebUrl } from "./redirect";

type Step = { kind: "password" } | { kind: "totp"; ticket: string };

type LinkState =
  { kind: "none" } | { kind: "loading" } | { kind: "ok"; username: string } | { kind: "failed" };

function tooMany(seconds: number): string {
  return seconds > 0
    ? `Too many attempts. Try again in ${seconds} seconds.`
    : "Too many attempts. Try again shortly.";
}

const NETWORK_ERROR = "Could not reach the FlakeRadar API. Check your connection and try again.";

export function LoginPage({
  captchaAvailable,
  provider = null,
  next = "/",
  logoutNote = false,
  onSignedIn,
}: {
  captchaAvailable: boolean;
  /** The provider login button, or null when provider login is off. */
  provider?: ProviderLoginOut | null;
  /** The same-install page to return to after a provider login. */
  next?: string;
  /** Say that the provider session may still be open after a federated logout. */
  logoutNote?: boolean;
  /** Called once a step answers ok: the shell re-reads /api/auth/state and
   *  moves to the return target it computed. */
  onSignedIn: () => Promise<void>;
}) {
  const [step, setStep] = useState<Step>({ kind: "password" });
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [captchaRequired, setCaptchaRequired] = useState(false);
  const [captchaPayload, setCaptchaPayload] = useState<string | null>(null);
  // Incremented on every failed attempt that asked for the captcha: the field
  // remounts, fetches a fresh challenge, and the old proof is not resent.
  const [captchaRound, setCaptchaRound] = useState(0);
  const [code, setCode] = useState("");
  const [useRecovery, setUseRecovery] = useState(false);
  const [providerErrorCode] = useState<string | null>(() =>
    new URLSearchParams(window.location.search).get("provider_error"),
  );
  const [error, setError] = useState<string | null>(() => providerErrorMessage(providerErrorCode));
  const [waitSeconds, setWaitSeconds] = useState(0);
  const [working, setWorking] = useState(false);
  const [providerBusy, setProviderBusy] = useState(false);
  const [showPasswordForm, setShowPasswordForm] = useState(false);
  // Read the single-use link once, into memory only. It is never stored in
  // localStorage, a title or a log, and never sent in a URL query string.
  const [linkToken] = useState<string | null>(() => {
    const raw = new URLSearchParams(window.location.search).get("link");
    return raw === null || raw === "" ? null : raw;
  });
  const [linkState, setLinkState] = useState<LinkState>(
    linkToken === null ? { kind: "none" } : { kind: "loading" },
  );
  // The username box takes focus on first load, except after a provider
  // refusal (focus goes to the alert) or on a link page (focus goes to the
  // provider button once the link names its User). The code box takes focus on
  // the step change, so keyboard users start where they type next.
  const usernameRef = useRef<HTMLInputElement>(null);
  const codeRef = useRef<HTMLInputElement>(null);
  const providerButtonRef = useRef<HTMLButtonElement>(null);
  const alertRef = useRef<HTMLParagraphElement>(null);
  const focusAlertOnError = useRef(false);
  const cameFromProvider = providerErrorCode !== null && providerErrorCode !== "";
  useEffect(() => {
    if (cameFromProvider) {
      alertRef.current?.focus();
      return;
    }
    if (linkToken !== null) return;
    usernameRef.current?.focus();
  }, [cameFromProvider, linkToken]);
  useEffect(() => {
    if (step.kind === "totp") codeRef.current?.focus();
  }, [step.kind]);
  useEffect(() => {
    if (linkToken !== null && linkState.kind === "ok" && provider !== null) {
      providerButtonRef.current?.focus();
    }
  }, [linkToken, linkState.kind, provider]);
  useEffect(() => {
    if (error !== null && focusAlertOnError.current) {
      focusAlertOnError.current = false;
      alertRef.current?.focus();
    }
  }, [error]);
  useEffect(() => {
    if (showPasswordForm && linkToken !== null && linkState.kind === "ok") {
      usernameRef.current?.focus();
    }
  }, [showPasswordForm, linkToken, linkState.kind]);

  // Take the link secret out of the address bar and the history entry at once.
  useLayoutEffect(() => {
    if (linkToken === null) return;
    const params = new URLSearchParams(window.location.search);
    params.delete("link");
    const query = params.toString();
    const clean = `${window.location.pathname}${query ? `?${query}` : ""}${window.location.hash}`;
    window.history.replaceState(null, "", clean);
  }, [linkToken]);

  useEffect(() => {
    if (linkToken === null) return;
    let cancelled = false;
    previewLink(linkToken)
      .then((outcome) => {
        if (cancelled) return;
        if (outcome.kind === "ok") {
          setLinkState({ kind: "ok", username: outcome.username });
        } else if (outcome.kind === "rate_limited") {
          setLinkState({ kind: "failed" });
          focusAlertOnError.current = true;
          setError(tooMany(outcome.retryAfterSeconds));
        } else {
          setLinkState({ kind: "failed" });
          focusAlertOnError.current = true;
          setError("This link is not valid or has expired. Ask an admin to send you a new link.");
        }
      })
      .catch(() => {
        if (cancelled) return;
        setLinkState({ kind: "failed" });
        focusAlertOnError.current = true;
        setError(NETWORK_ERROR);
      });
    return () => {
      cancelled = true;
    };
  }, [linkToken]);

  // The 429 wait counts down once, on the wall clock, and disables the form
  // while it runs.
  useEffect(() => {
    if (waitSeconds <= 0) return;
    const timer = setInterval(() => setWaitSeconds((s) => Math.max(0, s - 1)), 1000);
    return () => clearInterval(timer);
  }, [waitSeconds]);

  const apply = async (outcome: LoginOutcome): Promise<void> => {
    switch (outcome.kind) {
      case "ok":
        // The shell re-reads /api/auth/state (warnings, flags, the forced
        // password change) and routes from there — including the return target.
        await onSignedIn();
        return;
      case "totp_required":
        setStep({ kind: "totp", ticket: outcome.ticket });
        setCode("");
        setError(null);
        return;
      case "invalid":
        setError(outcome.detail);
        if (outcome.captchaRequired) {
          setCaptchaRequired(true);
          // A proof the server refused must not be sent again: a fresh
          // challenge, a fresh solve.
          setCaptchaPayload(null);
          setCaptchaRound((r) => r + 1);
        }
        return;
      case "rate_limited":
        setError(tooMany(outcome.retryAfterSeconds));
        setWaitSeconds(outcome.retryAfterSeconds);
        return;
    }
  };

  const submitPassword = async () => {
    setWorking(true);
    setError(null);
    try {
      const outcome = await login(username.trim(), password, captchaPayload ?? undefined);
      await apply(outcome);
    } catch {
      // No response at all (network down, the server gone): announce it.
      setError(NETWORK_ERROR);
    } finally {
      setWorking(false);
    }
  };

  const submitTotp = async (ticket: string) => {
    setWorking(true);
    setError(null);
    try {
      const outcome = await loginTotp(
        ticket,
        useRecovery ? { recovery_code: code.trim() } : { code: code.trim() },
      );
      await apply(outcome);
    } catch {
      setError(NETWORK_ERROR);
    } finally {
      setWorking(false);
    }
  };

  const providerReady =
    provider !== null && !providerBusy && (linkToken === null || linkState.kind === "ok");

  const startProvider = async () => {
    setProviderBusy(true);
    setError(null);
    try {
      const outcome = await startProviderLogin(next, linkToken);
      if (outcome.kind === "ok") {
        if (!isWebUrl(outcome.authorizeUrl)) {
          focusAlertOnError.current = true;
          setError(
            "The identity provider returned an invalid address. Ask an operator to check the provider settings.",
          );
          return;
        }
        assign(outcome.authorizeUrl);
        return;
      }
      focusAlertOnError.current = true;
      if (outcome.kind === "rate_limited") {
        setError(tooMany(outcome.retryAfterSeconds));
        return;
      }
      if (outcome.status === 404) {
        setError(
          linkToken === null
            ? "Provider login is not configured. Ask an operator to configure the identity provider."
            : "This link is not valid or has expired. Ask an admin to send you a new link.",
        );
      } else if (outcome.status === 502 || outcome.status === 503) {
        setError(
          "FlakeRadar could not reach the identity provider. Ask an operator to check the provider connection, or sign in with your password.",
        );
      } else {
        setError(GENERIC_PROVIDER_ERROR);
      }
    } catch {
      focusAlertOnError.current = true;
      setError(NETWORK_ERROR);
    } finally {
      setProviderBusy(false);
    }
  };

  const linkActive = linkToken !== null && linkState.kind === "ok";
  const hidePasswordForm = step.kind === "password" && linkActive && !showPasswordForm;
  const waiting = waitSeconds > 0;
  // A captcha proof is required only when the server asks for one and can
  // serve one; without the endpoint the message below explains the gap.
  const passwordReady =
    username.trim() !== "" &&
    password !== "" &&
    !waiting &&
    (!captchaRequired || !captchaAvailable || captchaPayload != null);

  return (
    <Centered>
      <main>
        <h1 className="text-base font-semibold">
          {step.kind === "password" ? "Sign in" : "Two-factor authentication"}
        </h1>
        <p className="mt-1 text-xs text-muted">
          {step.kind === "password"
            ? provider !== null
              ? "Sign in through your identity provider, or with the username and password an admin set for you."
              : "Sign in with the username and password an admin set for you."
            : useRecovery
              ? "Enter one of your recovery codes — each works once."
              : "Enter the 6-digit code from your authenticator app."}
        </p>
        {logoutNote && step.kind === "password" && (
          <p
            role="status"
            className="mt-3 rounded-md border border-line bg-surface px-3 py-2 text-[13px]"
          >
            You signed out of FlakeRadar. Your session at the identity provider may still be open.
            End it there if this computer is shared.
          </p>
        )}
        {error && (
          <p
            ref={alertRef}
            role="alert"
            tabIndex={-1}
            className="mt-3 rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
          >
            {error}
          </p>
        )}
        {step.kind === "password" && linkToken !== null && (
          <div className="mt-4 text-[13px] text-text-2">
            {linkState.kind === "loading" && (
              <p role="status" className="text-muted">
                Checking this link…
              </p>
            )}
            {linkState.kind === "ok" && (
              <p>
                This link connects the User <strong>{linkState.username}</strong> to your account at
                the identity provider. It works once. If this User has a password, the password and
                two-factor codes stop working. When rules exist, the Group mapping then sets their
                Access level and Scope.
              </p>
            )}
          </div>
        )}
        {step.kind === "password" && provider !== null && (
          <div className="mt-4 flex flex-col gap-2">
            <button
              ref={providerButtonRef}
              type="button"
              className="btn py-1.5 text-sm"
              disabled={!providerReady}
              onClick={() => void startProvider()}
            >
              {providerBusy ? "Opening the identity provider…" : provider.button_label}
            </button>
            {!linkActive && (
              <p className="text-center text-[11px] text-muted">or sign in with a password</p>
            )}
          </div>
        )}
        {step.kind === "password" && provider === null && linkToken !== null && (
          <p className="mt-4 text-[13px] text-text-2">
            Provider login is not configured. Ask an operator to configure the identity provider.
          </p>
        )}
        {step.kind === "password" && linkActive && !showPasswordForm && (
          <div className="mt-4 border-t border-line pt-4">
            <button
              type="button"
              className="text-xs text-muted underline hover:text-text"
              aria-controls="password-sign-in"
              aria-expanded={showPasswordForm}
              onClick={() => setShowPasswordForm(true)}
            >
              Sign in with a password instead
            </button>
          </div>
        )}
        {!hidePasswordForm && (
          <div className={linkActive ? "mt-4 border-t border-line pt-4" : undefined}>
            <form
              id="password-sign-in"
              className={`${linkActive ? "" : "mt-4 "}flex flex-col gap-3`}
              onSubmit={(e) => {
                e.preventDefault();
                void (step.kind === "password" ? submitPassword() : submitTotp(step.ticket));
              }}
            >
              {step.kind === "password" ? (
                <>
                  <label className="block text-xs text-text-2">
                    Username
                    <input
                      ref={usernameRef}
                      className="control mt-1 w-full"
                      value={username}
                      autoComplete="username"
                      spellCheck={false}
                      autoCapitalize="none"
                      onChange={(e) => setUsername(e.target.value)}
                    />
                  </label>
                  <label className="block text-xs text-text-2">
                    Password
                    <input
                      className="control mt-1 w-full"
                      type="password"
                      value={password}
                      autoComplete="current-password"
                      onChange={(e) => setPassword(e.target.value)}
                    />
                  </label>
                  {captchaRequired && captchaAvailable && (
                    <CaptchaField key={captchaRound} onPayload={setCaptchaPayload} />
                  )}
                  <button
                    type="submit"
                    className="btn mt-1 py-1.5 text-sm"
                    disabled={!passwordReady || working}
                  >
                    {waiting ? `Wait ${waitSeconds}s` : working ? "Signing in…" : "Sign in"}
                  </button>
                </>
              ) : (
                <>
                  <label className="block text-xs text-text-2">
                    {useRecovery ? "Recovery code" : "Authenticator code"}
                    <input
                      ref={codeRef}
                      className="control mt-1 w-full font-mono"
                      value={code}
                      autoComplete={useRecovery ? "off" : "one-time-code"}
                      spellCheck={false}
                      onChange={(e) => setCode(e.target.value)}
                    />
                  </label>
                  <label className="flex items-center gap-2 text-xs text-text-2">
                    <input
                      type="checkbox"
                      className="size-3.5 accent-(--signal)"
                      checked={useRecovery}
                      onChange={(e) => setUseRecovery(e.target.checked)}
                    />
                    Use a recovery code instead
                  </label>
                  <button
                    type="submit"
                    className="btn mt-1 py-1.5 text-sm"
                    disabled={code.trim() === "" || waiting || working}
                  >
                    {waiting ? `Wait ${waitSeconds}s` : working ? "Checking…" : "Verify"}
                  </button>
                </>
              )}
            </form>
          </div>
        )}
        {!captchaAvailable && captchaRequired && (
          <p className="mt-3 text-xs text-muted">
            The server asked for a challenge but serves none right now; the login rate limit still
            protects this account.
          </p>
        )}
      </main>
    </Centered>
  );
}
