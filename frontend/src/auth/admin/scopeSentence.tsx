// "All repos" or the repo list — the one scope sentence the Users and Tokens
// tables both show. A function, not a component, so the pieces file keeps its
// react-refresh-clean export set.
import type { ReactNode } from "react";

export function scopeSentence(allRepos: boolean, repos: string[]): ReactNode {
  if (allRepos) return "All repos";
  if (repos.length === 0) return <span className="text-muted">none</span>;
  return <span className="font-mono text-xs [overflow-wrap:anywhere]">{repos.join(", ")}</span>;
}
