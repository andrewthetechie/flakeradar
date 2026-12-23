// The glossary's spelling of a Tracker kind, shared by the Trackers and Repos
// pages.
import type { TrackerKind } from "../../api";

const KIND_LABEL: Record<TrackerKind, string> = {
  github: "GitHub",
  gitlab: "GitLab",
  forgejo: "Forgejo",
  plugin: "plugin",
};

/** The glossary's spelling of a Tracker kind, or "none" when unresolved. */
export function trackerKindLabel(kind: TrackerKind | null): string {
  return kind == null ? "none" : KIND_LABEL[kind];
}
