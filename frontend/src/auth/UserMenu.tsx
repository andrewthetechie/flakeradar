import { useEffect, useRef, useState } from "react";
import { useLocation, type Location } from "./routes";
import type { Me } from "./api";

/**
 * The header's user menu: the username, the account page, the admin pages for
 * admins, and log out. Opens on click, closes on Escape, on a selection and on
 * an outside click; the items are real links, so middle-click and "open in new
 * tab" behave.
 */
export function UserMenu({ me, onSignOut }: { me: Me; onSignOut: () => void }) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const location: Location = useLocation();

  // An outside click closes the menu; the Escape listener is per-open so a
  // closed menu adds nothing to the window.
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  // A path change (Back, a navigation from elsewhere) closes the menu too.
  useEffect(() => setOpen(false), [location.path]);

  const admin = me.access_level === "admin";
  const item = "block w-full px-3 py-1.5 text-left text-xs hover:bg-surface-2";

  return (
    <div ref={rootRef} className="relative">
      <button
        type="button"
        className="btn flex items-center gap-1.5"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <span className="max-w-40 truncate font-medium" title={me.username}>
          {me.username}
        </span>
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden className="text-muted">
          <path d="M1 3l4 4 4-4" fill="none" stroke="currentColor" strokeWidth="1.5" />
        </svg>
      </button>
      {open && (
        <div
          role="menu"
          aria-label={`Signed in as ${me.username}`}
          className="absolute right-0 z-40 mt-1 min-w-44 rounded-md border border-line bg-surface py-1 shadow-2xl"
        >
          <a role="menuitem" className={item} href="/account" onClick={() => setOpen(false)}>
            Account
          </a>
          {admin && (
            <>
              <div role="none" className="my-1 border-t border-line" />
              <a
                role="menuitem"
                className={item}
                href="/admin/users"
                onClick={() => setOpen(false)}
              >
                Users
              </a>
              <a
                role="menuitem"
                className={item}
                href="/admin/tokens"
                onClick={() => setOpen(false)}
              >
                API tokens
              </a>
              <a
                role="menuitem"
                className={item}
                href="/admin/audit"
                onClick={() => setOpen(false)}
              >
                Audit log
              </a>
            </>
          )}
          <div role="none" className="my-1 border-t border-line" />
          <button
            type="button"
            role="menuitem"
            className={item}
            onClick={() => {
              setOpen(false);
              onSignOut();
            }}
          >
            Log out
          </button>
        </div>
      )}
    </div>
  );
}
