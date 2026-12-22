import { useEffect, useRef, useState } from "react";
import { Overlay } from "../components/Overlay"; /**
 * The admin pages' one confirm dialog: a message, a Cancel/Confirm pair, and —
 * for the destructive actions — a typed confirmation that stays disabled until
 * the person types the expected text (the username, the repo, the token name).
 * A failure the confirm causes (a 409 the server refuses) is announced in the
 * dialog itself, so the person sees why nothing happened.
 */
export function ConfirmDialog({
  label,
  body,
  confirmText = "Confirm",
  /** When set, Confirm stays disabled until the input matches it exactly. */
  typeToConfirm,
  inputLabel,
  busy = false,
  error = null,
  onClose,
  onConfirm,
}: {
  label: string;
  body: React.ReactNode;
  confirmText?: string;
  typeToConfirm?: string;
  inputLabel?: string;
  busy?: boolean;
  error?: string | null;
  onClose: () => void;
  onConfirm: () => void;
}) {
  const [typed, setTyped] = useState("");
  const matched = typeToConfirm === undefined || typed === typeToConfirm;
  // Focus the first control when the dialog opens, so keyboard users land in
  // the typed-confirmation input (or on the confirm button) without tabbing
  // from the page.
  const inputRef = useRef<HTMLInputElement>(null);
  const confirmRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    (typeToConfirm === undefined ? confirmRef : inputRef).current?.focus();
    // The target depends only on whether the dialog asks for typed text.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <Overlay variant="modal" label={label} onClose={onClose}>
      <h2 className="mb-2 text-base font-semibold">{label}</h2>
      <div className="mb-3 text-sm text-text-2">{body}</div>
      {error && (
        <div
          role="alert"
          className="mb-3 rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
        >
          {error}
        </div>
      )}
      {typeToConfirm !== undefined && (
        <label className="mb-3 block text-xs text-text-2">
          {inputLabel ?? `Type ${typeToConfirm} to confirm`}
          <input
            ref={inputRef}
            className="control mt-1 w-full font-mono text-xs"
            value={typed}
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => setTyped(e.target.value)}
          />
        </label>
      )}
      <div className="flex justify-end gap-2">
        <button type="button" className="btn" onClick={onClose} disabled={busy}>
          Cancel
        </button>
        <button
          ref={confirmRef}
          type="button"
          className="btn border-critical/60 text-critical disabled:hover:border-critical/60"
          disabled={!matched || busy}
          onClick={onConfirm}
        >
          {busy ? "Working…" : confirmText}
        </button>
      </div>
    </Overlay>
  );
}
