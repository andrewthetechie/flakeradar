import { useState } from "react";

/** A copy affordance with the standard two-second "Copied" ack. The clipboard
 *  API needs a secure context; on the plain-HTTP installs ALTCHA already skips
 *  (issue 430), and a failed copy keeps the secret selectable as today. */
export function CopyButton({ text, label }: { text: string; label: string }) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    } catch {
      // Clipboard blocked (insecure context): nothing to announce; the text
      // stays selectable.
    }
  };
  return (
    <button type="button" className="btn" onClick={() => void copy()} aria-label={label}>
      {copied ? "Copied" : "Copy"}
    </button>
  );
}
