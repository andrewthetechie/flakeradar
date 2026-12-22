// The login page: password first, then — when the user has 2FA — a code or
// recovery code under the ticket the first step hands out. The server may ask
// for an ALTCHA proof of work after repeated failures (401 with
// captcha_required), and may slow the next attempt down (429 with Retry-After,
// counted down on the button). Focus follows the step change, and every error
// is announced through a role="alert" line.
import { useEffect, useRef, useState } from "react";
import { Centered } from "./Root";
import { login, loginTotp, type LoginOutcome } from "./api";
import { CaptchaField } from "./CaptchaField";

type Step = { kind: "password" } | { kind: "totp"; ticket: string };

export function LoginPage({
  captchaAvailable,
  onSignedIn,
}: {
  captchaAvailable: boolean;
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
  const [error, setError] = useState<string | null>(null);
  const [waitSeconds, setWaitSeconds] = useState(0);
  const [working, setWorking] = useState(false);
  // The username box takes focus on first load, and the code box takes it on
  // the step change, so keyboard users start where they type next.
  const usernameRef = useRef<HTMLInputElement>(null);
  const codeRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    usernameRef.current?.focus();
  }, []);
  useEffect(() => {
    if (step.kind === "totp") codeRef.current?.focus();
  }, [step.kind]);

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
        setError(
          outcome.retryAfterSeconds > 0
            ? `Too many attempts. Try again in ${outcome.retryAfterSeconds} seconds.`
            : "Too many attempts. Try again shortly.",
        );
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
      setError("Could not reach the FlakeRadar API. Check your connection and try again.");
    } finally {
      setWorking(false);
    }
  };

  const submitTotp = async () => {
    if (!step.kind || step.kind !== "totp") return;
    setWorking(true);
    setError(null);
    try {
      const outcome = await loginTotp(
        step.ticket,
        useRecovery ? { recovery_code: code.trim() } : { code: code.trim() },
      );
      await apply(outcome);
    } catch {
      setError("Could not reach the FlakeRadar API. Check your connection and try again.");
    } finally {
      setWorking(false);
    }
  };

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
            ? "Sign in with the username and password an admin set for you."
            : useRecovery
              ? "Enter one of your recovery codes — each works once."
              : "Enter the 6-digit code from your authenticator app."}
        </p>
        {error && (
          <p
            role="alert"
            className="mt-3 rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
          >
            {error}
          </p>
        )}
        <form
          className="mt-4 flex flex-col gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            void (step.kind === "password" ? submitPassword() : submitTotp());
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
