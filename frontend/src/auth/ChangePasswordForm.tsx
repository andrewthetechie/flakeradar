// The change-password form, shared by two callers: the forced gate the shell
// shows while `must_change_password` is set, and the Account page's password
// section. It shows the four rules and which are met, sends
// POST /api/account/password, and calls refresh() — which lifts the gate,
// because the re-read state answers must_change_password: false.
import { useRef, useState } from "react";
import { ApiRequestError, changePassword } from "./api";
import { PASSWORD_RULES, passwordValid } from "./passwordRules";

export function ChangePasswordForm({ onSaved }: { onSaved: () => Promise<void> }) {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  const valid = passwordValid(next);
  const mismatch = confirm !== "" && confirm !== next;
  const sameAsCurrent = current !== "" && next === current;
  const ready = current !== "" && valid && confirm === next && !sameAsCurrent && !working;
  const headingRef = useRef<HTMLHeadingElement>(null);

  const submit = async () => {
    setWorking(true);
    setError(null);
    try {
      await changePassword(current, next);
      setCurrent("");
      setNext("");
      setConfirm("");
      await onSaved();
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    } finally {
      setWorking(false);
    }
  };

  return (
    <form
      className="flex flex-col gap-3"
      onSubmit={(e) => {
        e.preventDefault();
        if (ready) void submit();
      }}
    >
      <h2 ref={headingRef} tabIndex={-1} className="text-[15px] font-semibold">
        Password
      </h2>
      {error && (
        <p
          role="alert"
          className="rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
        >
          {error}
        </p>
      )}
      <label className="block text-xs text-text-2">
        Current password
        <input
          className="control mt-1 w-full"
          type="password"
          autoComplete="current-password"
          value={current}
          onChange={(e) => setCurrent(e.target.value)}
        />
      </label>
      <label className="block text-xs text-text-2">
        New password
        <input
          className="control mt-1 w-full"
          type="password"
          autoComplete="new-password"
          value={next}
          onChange={(e) => setNext(e.target.value)}
        />
      </label>
      {sameAsCurrent && (
        <p className="text-xs text-critical">
          The new password must be different from your current password.
        </p>
      )}
      <ul className="text-xs text-muted" aria-label="Password rules">
        {PASSWORD_RULES.map((rule) => {
          const met = next !== "" && rule.met(next);
          return (
            <li key={rule.label} className={met ? "text-good" : undefined}>
              {met ? "✓" : "○"} {rule.label}
            </li>
          );
        })}
      </ul>
      <label className="block text-xs text-text-2">
        Repeat new password
        <input
          className="control mt-1 w-full"
          type="password"
          autoComplete="new-password"
          value={confirm}
          onChange={(e) => setConfirm(e.target.value)}
        />
      </label>
      {mismatch && <p className="text-xs text-critical">The two new passwords differ.</p>}
      <div>
        <button type="submit" className="btn py-1.5 text-sm" disabled={!ready}>
          {working ? "Saving…" : "Change password"}
        </button>
      </div>
    </form>
  );
}
