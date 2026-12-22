import { breakable } from "../breakable";
import { CopyButton } from "./CopyButton";

/**
 * The once-only reveal: a token secret or a batch of recovery codes, shown
 * until dismissed, with copy (and download for the recovery codes). The server
 * stores only hashes, so this is the one look anyone gets — the panel says so.
 */
export function SecretOnce({
  title,
  lines,
  filename,
  onDismiss,
  dismissLabel = "Done",
}: {
  title: string;
  lines: string[];
  /** When set, a download button offers the lines as a text file. */
  filename?: string | null;
  onDismiss: () => void;
  dismissLabel?: string;
}) {
  const text = lines.join("\n");
  // Data URI, not createObjectURL: it needs no revoke bookkeeping and works
  // the same in jsdom, and ten codes is a few hundred bytes.
  const downloadHref = filename
    ? `data:text/plain;charset=utf-8,${encodeURIComponent(text)}`
    : null;
  return (
    <div
      role="group"
      aria-labelledby="secret-once-title"
      className="rounded-lg border border-signal/60 bg-signal/10 px-3.5 py-3 text-[13px]"
    >
      <h3 id="secret-once-title" className="font-semibold">
        {title}
      </h3>
      <p className="mt-0.5 text-xs text-text-2">
        Shown once. Store it now — it cannot be displayed again.
      </p>
      <pre className="mt-2 overflow-x-auto rounded-md border border-line bg-surface px-3 py-2 font-mono text-xs leading-relaxed">
        {lines.map((line, i) => (
          <div key={`${i}-${line.slice(0, 8)}`}>{breakable(line)}</div>
        ))}
      </pre>
      <div className="mt-2 flex flex-wrap items-center gap-2">
        <CopyButton text={text} label="Copy to clipboard" />
        {downloadHref && filename && (
          <a className="btn" href={downloadHref} download={filename}>
            Download
          </a>
        )}
        <button type="button" className="btn" onClick={onDismiss}>
          {dismissLabel}
        </button>
      </div>
    </div>
  );
}
