// The first-run page (issue 430, story 17): a fresh install has no user, so
// there is nothing to sign in with yet. The page names the one command that
// creates the first admin; after it runs, this page hands over to /login.
import { useEffect } from "react";
import { Centered } from "./Root";
import { navigate, useLocation } from "./routes";

export const SETUP_COMMAND = "flakeradar admin create <username>";

export function SetupPage() {
  const { path } = useLocation();
  // The address bar should say /setup, whichever path was typed.
  useEffect(() => {
    if (path !== "/setup") navigate("/setup", true);
  }, [path]);

  return (
    <Centered>
      <main>
        <h1 tabIndex={-1} className="text-base font-semibold">
          Set up FlakeRadar
        </h1>
        <p className="mt-2 text-sm text-text-2">
          This instance has no users yet. Create the first admin on the server, then sign in:
        </p>
        <pre className="mt-3 overflow-x-auto rounded-md border border-line bg-surface px-3 py-2.5 font-mono text-xs">
          {SETUP_COMMAND}
        </pre>
        <p className="mt-2 text-xs text-muted">
          Replace <code className="font-mono">&lt;username&gt;</code> with the admin's name. The
          command prompts for a password on the terminal; it is never an argument.
        </p>
        {/* A full navigation, not a SPA move: the state call has to run again
            once the command has created the admin. */}
        <a className="btn mt-4 inline-block py-1.5 text-sm" href="/login">
          Go to sign in
        </a>
      </main>
    </Centered>
  );
}
