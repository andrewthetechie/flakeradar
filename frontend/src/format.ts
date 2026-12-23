import type { Issue } from "./api";

/** Two-decimal score that never rounds UP across the flake threshold:
 *  0.2975 shows as 0.29 (suspect), not 0.30 next to a "suspect" tier.
 *  The epsilon absorbs float error (0.29 * 100 = 28.999…). */
export function formatScore(score: number): string {
  return (Math.floor(score * 100 + 1e-9) / 100).toFixed(2);
}

/** "Jan 5, 09:07 AM" — the dashboard's one date-and-time spelling. A missing
 *  or unparseable value becomes "—", never "Invalid Date". */
export function formatWhen(iso: string | null | undefined, locale?: string): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "—";
  return d.toLocaleString(locale, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

/** `formatWhen` for an expiry, which can be years away: any year but the
 *  current one is named. A missing or unparseable value becomes "—". */
export function formatExpiry(
  iso: string | null | undefined,
  now: number = Date.now(),
  locale?: string,
): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "—";
  return d.toLocaleString(locale, {
    year: d.getFullYear() === new Date(now).getFullYear() ? undefined : "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

/** "Jan 5" — the short date spelling, without the time. */
export function formatDay(iso: string, locale?: string): string {
  return new Date(iso).toLocaleDateString(locale, {
    month: "short",
    day: "numeric",
  });
}

/** Whole days from now until an ISO timestamp, rounding a partial day up. */
export function daysUntil(iso: string, now: number = Date.now()): number {
  return Math.ceil((Date.parse(iso) - now) / 86_400_000);
}

/** "3 days ago" — how long a failed Report has been sitting in the queue. */
export function reportAge(iso: string, now: number = Date.now()): string {
  const hours = Math.max(0, Math.floor((now - new Date(iso).getTime()) / 3_600_000));
  if (hours < 24) return hours <= 1 ? "1 hour ago" : `${hours} hours ago`;
  const days = Math.floor(hours / 24);
  return days === 1 ? "1 day ago" : `${days} days ago`;
}

/** True while an acknowledgement is live: a set end date still in the future. */
export function isAcknowledged(until: string | null, now: number = Date.now()): boolean {
  return until != null && Date.parse(until) > now;
}

/** The Issue link label: a GitHub key shows with a leading '#'. */
export function formatIssueKey(issue: Issue): string {
  return issue.tracker_kind === "github" ? `#${issue.key}` : issue.key;
}
