// The Account page's 2FA section (issue 430, stories 30-32, 35). Off: set up
// with a QR code (an img data URI — the server's SVG is never rendered as raw
// HTML), the manual key, a confirm code, and the ten recovery codes shown once
// with copy and download. On: disable with the current password. When the
// server has no encryption key, the whole section collapses to one line saying why.
import { useEffect, useRef, useState } from "react";
import { breakable } from "../breakable";
import { ApiRequestError, confirmTotp, disableTotp, startTotp, type TotpSetup } from "./api";
import { useAuth } from "./AuthContext";
import { CopyButton } from "./CopyButton";
import { SecretOnce } from "./SecretOnce";

export function TotpSection() {
  const { me, totpAvailable, refresh } = useAuth();

  if (!totpAvailable) {
    return (
      <section
        className="rounded-xl border border-line bg-surface px-4 py-4"
        aria-label="Two-factor authentication"
      >
        <h2 className="text-[15px] font-semibold">Two-factor authentication</h2>
        <p className="mt-1 text-sm text-text-2">
          Not available: the server has no encryption key configured (FLAKERADAR_ENCRYPTION_KEY or
          FLAKERADAR_ENCRYPTION_KEY_FILE), so it cannot store authenticator secrets safely.
        </p>
      </section>
    );
  }

  return (
    <section
      className="rounded-xl border border-line bg-surface px-4 py-4"
      aria-label="Two-factor authentication"
    >
      <h2 className="text-[15px] font-semibold">Two-factor authentication</h2>
      {me.totp_enabled ? (
        <Enabled onDisable={() => void refresh()} />
      ) : (
        <Disabled onEnabled={() => void refresh()} />
      )}
    </section>
  );
}

/** The set-up flow: password → QR + key → confirm code → recovery codes once. */
function Disabled({ onEnabled }: { onEnabled: () => void }) {
  const [setup, setSetup] = useState<TotpSetup | null>(null);
  const [recovery, setRecovery] = useState<string[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  if (recovery) {
    return (
      <div className="mt-3">
        <p role="status" className="mb-2 text-sm text-good">
          Two-factor authentication is on. Your other sessions and MCP clients have
          ended; this one stays signed in.
        </p>
        <SecretOnce
          title="Recovery codes"
          lines={recovery}
          filename="flakeradar-recovery-codes.txt"
          dismissLabel="I saved my codes"
          onDismiss={() => {
            setRecovery(null);
            onEnabled();
          }}
        />
      </div>
    );
  }

  if (setup) {
    return (
      <ConfirmStep
        setup={setup}
        onCancel={() => setSetup(null)}
        onConfirmed={(codes) => {
          setSetup(null);
          setRecovery(codes);
        }}
      />
    );
  }

  return (
    <div className="mt-2">
      <p className="text-sm text-text-2">
        Codes from an authenticator app, with ten recovery codes. Not required today. Turning on 2FA
        signs out your other sessions and disconnects your MCP clients.
      </p>
      <StartForm onStart={setSetup} onError={setError} />
      {error && (
        <p role="alert" className="mt-2 text-[13px] text-critical">
          {error}
        </p>
      )}
    </div>
  );
}

/** The password step of set-up (and disable): the server checks it. */
function StartForm({
  onStart,
  onError,
  actionLabel = "Set up 2FA",
}: {
  onStart: (setup: TotpSetup) => void;
  onError: (message: string) => void;
  actionLabel?: string;
}) {
  const [password, setPassword] = useState("");
  const [working, setWorking] = useState(false);
  return (
    <form
      className="mt-2 flex flex-wrap items-end gap-2"
      onSubmit={async (e) => {
        e.preventDefault();
        setWorking(true);
        try {
          onStart(await startTotp(password));
        } catch (err) {
          onError(err instanceof ApiRequestError ? err.detail : String(err));
        } finally {
          setWorking(false);
        }
      }}
    >
      <label className="block text-xs text-text-2">
        Current password
        <input
          className="control mt-1 w-56"
          type="password"
          autoComplete="current-password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
        />
      </label>
      <button type="submit" className="btn py-1.5 text-sm" disabled={password === "" || working}>
        {working ? "Working…" : actionLabel}
      </button>
    </form>
  );
}

/** The QR + key + confirm-code step. */
function ConfirmStep({
  setup,
  onCancel,
  onConfirmed,
}: {
  setup: TotpSetup;
  onCancel: () => void;
  onConfirmed: (codes: string[]) => void;
}) {
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  const [qrUrl, setQrUrl] = useState("");
  // The code input takes focus when the step opens.
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    inputRef.current?.focus();
  }, []);
  // The QR SVG encodes the authenticator secret: an opaque Blob URL keeps it
  // out of any data: URL, and revoking it when the step closes frees it.
  useEffect(() => {
    const url = URL.createObjectURL(new Blob([setup.qr_svg], { type: "image/svg+xml" }));
    setQrUrl(url);
    return () => URL.revokeObjectURL(url);
  }, [setup.qr_svg]);

  return (
    <div className="mt-3 flex flex-col gap-3 text-sm text-text-2">
      <p>Scan with your authenticator app, or enter the key by hand.</p>
      {/* The QR arrives as an SVG document; an img Blob URL keeps it markup-
          inert without putting the secret in a data: URL. */}
      {qrUrl !== "" && (
        <img
          src={qrUrl}
          alt="QR code with this account's authenticator secret"
          className="w-44 border border-line bg-white p-1"
        />
      )}
      <div className="flex items-center gap-2">
        <code className="rounded border border-line bg-surface-2 px-2 py-1 font-mono text-xs [overflow-wrap:anywhere]">
          {breakable(setup.secret)}
        </code>
        <CopyButton text={setup.secret} label="Copy the manual key" />
      </div>
      {error && (
        <p role="alert" className="text-[13px] text-critical">
          {error}
        </p>
      )}
      <form
        className="flex flex-wrap items-end gap-2"
        onSubmit={async (e) => {
          e.preventDefault();
          setWorking(true);
          setError(null);
          try {
            const { recovery_codes } = await confirmTotp(code.trim());
            onConfirmed(recovery_codes);
          } catch (err) {
            setError(err instanceof ApiRequestError ? err.detail : String(err));
          } finally {
            setWorking(false);
          }
        }}
      >
        <label className="block text-xs text-text-2">
          Code from the app
          <input
            ref={inputRef}
            className="control mt-1 w-32 font-mono"
            value={code}
            autoComplete="one-time-code"
            spellCheck={false}
            onChange={(e) => setCode(e.target.value)}
          />
        </label>
        <button type="button" className="btn py-1.5 text-sm" onClick={onCancel}>
          Cancel
        </button>
        <button
          type="submit"
          className="btn py-1.5 text-sm"
          disabled={code.trim() === "" || working}
        >
          {working ? "Checking…" : "Confirm"}
        </button>
      </form>
    </div>
  );
}

/** The enabled state: a disable form under the password. */
function Enabled({ onDisable }: { onDisable: () => void }) {
  const { error, form } = useDisableForm(onDisable);
  return (
    <div className="mt-2">
      <p className="text-sm text-good">On — codes required at sign-in.</p>
      {error && (
        <p role="alert" className="mb-2 text-[13px] text-critical">
          {error}
        </p>
      )}
      {form}
    </div>
  );
}

function useDisableForm(onDisabled: () => void) {
  const [error, setError] = useState<string | null>(null);
  const [password, setPassword] = useState("");
  const [working, setWorking] = useState(false);
  const submit = async () => {
    setWorking(true);
    setError(null);
    try {
      await disableTotp(password);
      setPassword("");
      onDisabled();
    } catch (err) {
      setError(err instanceof ApiRequestError ? err.detail : String(err));
    } finally {
      setWorking(false);
    }
  };
  const form = (
    <form
      className="mt-2 flex flex-wrap items-end gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <label className="block text-xs text-text-2">
        Current password
        <input
          className="control mt-1 w-56"
          type="password"
          autoComplete="current-password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
        />
      </label>
      <button type="submit" className="btn py-1.5 text-sm" disabled={password === "" || working}>
        {working ? "Working…" : "Turn off 2FA"}
      </button>
    </form>
  );
  return { error, form };
}
