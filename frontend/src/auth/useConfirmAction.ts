// Runs one async action through a dialog's busy/error state: the confirm
// clears, the server's detail lands in the dialog, a success closes it. Shared
// by every confirm on the admin and account pages.
import { useState } from "react";
import { ApiRequestError } from "./api";

export function useConfirmAction(close: () => void): {
  busy: boolean;
  error: string | null;
  run: (action: () => Promise<unknown>) => Promise<void>;
} {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      close();
    } catch (e) {
      setError(e instanceof ApiRequestError ? e.detail : String(e));
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, run };
}
