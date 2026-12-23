import type { ReactNode, MouseEvent } from "react";
import type { Issue } from "../api";
import { safeHttpUrl } from "../safeUrl";

/** The text label a non-open link state carries; open needs no label. */
function issueStateLabel(state: Issue["state"]): string | null {
  if (state === "declined") return "declined";
  if (state === "moved") return "moved";
  return null;
}

/** Link to a Test's or Job's issue on its Tracker; renders nothing until a link
 *  exists (ADR 0018). A declined or moved link says so in text, not by color
 *  alone, and the URL is always the Tracker's own — none is built here. */
export function IssueLink({
  issue,
  className,
  title,
  onClick,
  children,
}: {
  issue: Issue | null;
  className?: string;
  title?: string;
  onClick?: (e: MouseEvent) => void;
  children: ReactNode;
}) {
  if (issue == null) return null;
  const href = safeHttpUrl(issue.url);
  const state = issueStateLabel(issue.state);
  return (
    <a
      href={href ?? undefined}
      onClick={onClick}
      target="_blank"
      rel="noreferrer"
      className={className}
      title={title}
    >
      {children}
      {state ? ` (${state})` : null}
    </a>
  );
}
