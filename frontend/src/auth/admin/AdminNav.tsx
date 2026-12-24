// The admin pages' shared tab bar. A tab is a link, so it is a real
// navigation (the shell re-reads nothing; the path alone picks the page) and
// behaves with middle-click like any other link.
const TABS = [
  { path: "/admin/users", label: "Users" },
  { path: "/admin/group-mappings", label: "Group mapping" },
  { path: "/admin/tokens", label: "API tokens" },
  { path: "/admin/trackers", label: "Trackers" },
  { path: "/admin/repos", label: "Repos" },
  { path: "/admin/audit", label: "Audit log" },
] as const;

export function AdminNav({ current }: { current: string }) {
  return (
    <nav aria-label="Admin pages" className="mb-4 flex flex-wrap gap-1 border-b border-line">
      {TABS.map((tab) =>
        tab.path === current ? (
          <span
            key={tab.path}
            aria-current="page"
            className="-mb-px border-x border-t border-line bg-surface px-3 py-1.5 text-[13px] font-semibold"
          >
            {tab.label}
          </span>
        ) : (
          <a
            key={tab.path}
            href={tab.path}
            className="-mb-px border border-transparent px-3 py-1.5 text-[13px] text-text-2 hover:text-text"
          >
            {tab.label}
          </a>
        ),
      )}
    </nav>
  );
}
