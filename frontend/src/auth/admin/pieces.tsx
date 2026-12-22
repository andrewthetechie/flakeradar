// Small pieces the three admin pages share: the section frame, the status
// badge, the access-level pill, and the scope sentence ("All repos" or the
// repo list).
import type { ReactNode } from "react";
import type { TokenStatus } from "../adminApi";
import type { AccessLevel } from "../api";

export function AdminSection({
  title,
  hint,
  actions,
  children,
  label,
}: {
  title: string;
  hint?: string;
  actions?: ReactNode;
  children: ReactNode;
  /** Accessible name when the section is targeted by tests. */
  label?: string;
}) {
  return (
    <section className="rounded-xl border border-line bg-surface" aria-label={label ?? title}>
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-3">
        <div>
          <h2 className="text-[15px] font-semibold">{title}</h2>
          {hint && <p className="mt-0.5 text-xs text-muted">{hint}</p>}
        </div>
        {actions}
      </div>
      {children}
    </section>
  );
}

/** The one error line the admin pages share: role="alert", so a refused
 *  change (a 409 the server explains) is announced. */
export function AdminError({ message }: { message: string | null }) {
  if (!message) return null;
  return (
    <p
      role="alert"
      className="mb-3 rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
    >
      {message}
    </p>
  );
}

const LEVEL_LABEL: Record<AccessLevel, string> = { read: "read", write: "write", admin: "admin" };

export function AccessPill({ level }: { level: AccessLevel }) {
  return (
    <span className="rounded border border-line bg-surface-2 px-1.5 py-0.5 font-mono text-[11px]">
      {LEVEL_LABEL[level]}
    </span>
  );
}

const STATUS_STYLE: Record<TokenStatus, string> = {
  active: "border-line text-text-2",
  expiring: "border-(--signal)/60 text-signal",
  expired: "border-critical/60 text-critical",
  revoked: "border-line text-muted line-through",
};

export function StatusBadge({ status }: { status: TokenStatus }) {
  return (
    <span className={`rounded border px-1.5 py-0.5 text-[11px] ${STATUS_STYLE[status]}`}>
      {status}
    </span>
  );
}
