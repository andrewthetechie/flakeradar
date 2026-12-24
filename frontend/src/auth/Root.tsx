// The shell: the app's first call is GET /api/auth/state, and everything the
// user sees branches on it. setup_required shows /setup (nothing else exists on
// a fresh install); no user shows /login; a user reaches the dashboard, the
// account page or the admin pages — never the dashboard's data before login,
// because the dashboard mounts only after the state call answers with a user.
//
// The 401 rule (issue 430): any 401 from any signed-in call sends the user to
// /login with the current path and query as the return target, and login sends
// them back to exactly that page. The hook lives in auth/api.ts; only the
// return-target rule lives here.
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import App from "../App";
import { ThemeToggle } from "../components/ThemeToggle";
import {
  fetchAuthState,
  logout,
  setUnauthorizedHandler,
  type AuthState,
  type AuthWarning,
  type Me,
} from "./api";
import { setTelemetry } from "../telemetry/hook";
import { AuthContext, type AuthInfo } from "./AuthContext";
import { AccountPage } from "./AccountPage";
import { AuthorizePage } from "./AuthorizePage";
import { AuditPage } from "./admin/AuditPage";
import { GroupMappingsPage } from "./admin/GroupMappingsPage";
import { ReposPage } from "./admin/ReposPage";
import { TokensPage } from "./admin/TokensPage";
import { TrackersPage } from "./admin/TrackersPage";
import { UsersPage } from "./admin/UsersPage";
import { ChangePasswordGate } from "./ChangePasswordGate";
import { LoginPage } from "./LoginPage";
import { SetupPage } from "./SetupPage";
import { UserMenu } from "./UserMenu";
import {
  currentReturnTarget,
  isAuthPage,
  linkTokenFromHash,
  loginUrlFor,
  navigate,
  removeLinkFromFragment,
  returnTargetFrom,
  useLocation,
} from "./routes";

export default function Root() {
  const location = useLocation();
  const [state, setState] = useState<AuthState | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  // A 401 mid-session ends the signed-in render at once, even before the next
  // state call: the pages' requests would only 401 again.
  const [lostSession, setLostSession] = useState(false);
  // The provider session note shows on /login after a federated User logs out.
  const [logoutNote, setLogoutNote] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const nextState = await fetchAuthState();
      setState(nextState);
      if (nextState.user !== null) setLogoutNote(false);
      setLostSession(false);
      setLoadError(null);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  // The one 401 witness: a session that died mid-use. Rewrite this entry to
  // /login?next=<here> (replace: Back must not return to the dead page), drop
  // the signed-in render immediately, and let the page's own error banner say
  // what happened to the request.
  useEffect(() => {
    setUnauthorizedHandler(() => {
      if (isAuthPage(window.location.pathname)) return;
      setLostSession(true);
      navigate(loginUrlFor(currentReturnTarget()), true);
    });
    return () => setUnauthorizedHandler(null);
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // The telemetry module is loaded only when the server says it is on for a
  // signed-in User whose session is alive, and its queue dies with the module
  // when the User changes or signs out. A failed load changes nothing the
  // dashboard does.
  const telemetryUser = state?.user?.id ?? null;
  const telemetryOn = state?.telemetry === true && state.user !== null && !lostSession;
  const telemetryEpoch = useRef(0);
  const telemetryRef = useRef<{ stop(): void } | null>(null);
  const stopTelemetry = useCallback(() => {
    telemetryEpoch.current += 1;
    setTelemetry(null);
    const active = telemetryRef.current;
    telemetryRef.current = null;
    active?.stop();
  }, []);
  useEffect(() => {
    if (!telemetryOn) {
      stopTelemetry();
      return;
    }
    const epoch = ++telemetryEpoch.current;
    let cancelled = false;
    void import("../telemetry/index")
      .then(({ startTelemetry }) => {
        if (cancelled || epoch !== telemetryEpoch.current) return;
        const telemetry = startTelemetry({ onStopped: () => setTelemetry(null) });
        telemetryRef.current = telemetry;
        setTelemetry(telemetry);
      })
      .catch(() => {
        // Telemetry never changes what the dashboard does.
      });
    return () => {
      cancelled = true;
      stopTelemetry();
    };
  }, [telemetryOn, telemetryUser, stopTelemetry]);

  // A link pasted into an open tab changes only the fragment, which loads nothing.
  useEffect(() => {
    const reloadForLink = () => {
      if (linkTokenFromHash(window.location.hash) !== null) window.location.reload();
    };
    window.addEventListener("hashchange", reloadForLink);
    return () => window.removeEventListener("hashchange", reloadForLink);
  }, []);

  // A signed-in visitor who opens a link still loses the secret from the address.
  useLayoutEffect(() => {
    if (state !== null && (state.setup_required || state.user !== null)) {
      removeLinkFromFragment();
    }
  }, [state]);

  const signOut = useCallback(async () => {
    stopTelemetry();
    const federated = state?.user?.login_method === "federated";
    try {
      await logout();
    } catch {
      // A failed logout (the session already died) must not trap the user:
      // the re-read state below is what decides the next page.
    }
    setLogoutNote(federated);
    await refresh();
    navigate("/login", true);
  }, [refresh, state?.user?.login_method, stopTelemetry]);

  if (state == null) {
    return (
      <Centered>
        {loadError ? (
          <div role="alert" className="text-center">
            <p className="text-sm">Could not reach the FlakeRadar API ({loadError}).</p>
            <button type="button" className="btn mt-3" onClick={() => void refresh()}>
              Try again
            </button>
          </div>
        ) : (
          <p className="animate-pulse text-sm text-muted" role="status">
            Loading FlakeRadar…
          </p>
        )}
      </Centered>
    );
  }

  // Fresh install: only /setup exists, whichever path was typed.
  if (state.setup_required) {
    return (
      <>
        <Rewrite to="/setup" />
        <SetupPage />
      </>
    );
  }

  const me = state.user;

  // Signed out — by state or by a 401: only /login exists, carrying where the
  // user was headed. Any path of the app is a return target, dashboard and its
  // query included (`/?repo=x&test=9` comes back after login); /login and
  // /setup keep the `?next=` they already carry.
  if (!me || lostSession) {
    const target = isAuthPage(location.path)
      ? returnTargetFrom(location.search)
      : `${location.path}${location.search}`;
    const onSignedIn = async () => {
      await refresh();
      navigate(target);
    };
    const providerError = new URLSearchParams(location.search).get("provider_error");
    const url = loginUrlFor(target, providerError);
    return (
      <>
        <Rewrite to={url} />
        <LoginPage
          captchaAvailable={state.captcha_available}
          provider={state.provider ?? null}
          next={target}
          logoutNote={logoutNote}
          onSignedIn={onSignedIn}
        />
      </>
    );
  }

  const auth = info(state, me, refresh, signOut);

  // A password an admin set must be replaced before anything else answers 200.
  if (me.must_change_password) {
    return (
      <AuthContext.Provider value={auth}>
        <ChangePasswordGate />
      </AuthContext.Provider>
    );
  }

  // A non-admin on an admin path sees the dashboard: the pages below render
  // only for admins, and the URL needs no rewriting to enforce that.
  if (location.path.startsWith("/admin/") && me.access_level !== "admin") {
    return (
      <AuthContext.Provider value={auth}>
        <DashboardFrame me={me} auth={auth} />
      </AuthContext.Provider>
    );
  }

  const page = (() => {
    switch (location.path) {
      case "/oauth/authorize":
        // The MCP approval page: the decision card, centered, with the
        // provider above it.
        return <AuthorizePage />;
      case "/account":
        return <AccountPage />;
      case "/admin/users":
        return <UsersPage />;
      case "/admin/group-mappings":
        return <GroupMappingsPage />;
      case "/admin/tokens":
        return <TokensPage />;
      case "/admin/trackers":
        return <TrackersPage />;
      case "/admin/repos":
        return <ReposPage />;
      case "/admin/audit":
        return <AuditPage />;
      default:
        // The dashboard mounts only here: signed in, password current.
        return <DashboardFrame me={me} auth={auth} />;
    }
  })();

  if (location.path.startsWith("/admin/") || location.path === "/account") {
    return (
      <AuthContext.Provider value={auth}>
        <PageFrame me={me} auth={auth}>
          {page}
        </PageFrame>
      </AuthContext.Provider>
    );
  }

  // The dashboard frame is App's own header (its controls, the user menu);
  // only the admin banner is added above it.
  return <AuthContext.Provider value={auth}>{page}</AuthContext.Provider>;
}

/** Rewrites the address bar once on mount (replace: the rewritten URL is not
 *  a place the user visited). The setup page and the signed-out shell both use
 *  it to make the visible path match the page they show. */
function Rewrite({ to }: { to: string }) {
  useEffect(() => {
    if (window.location.pathname + window.location.search !== to) navigate(to, true);
  }, [to]);
  return null;
}

/** The value the pages read: the state call's answer plus the two moves. */
function info(
  state: AuthState,
  me: Me,
  refresh: () => Promise<void>,
  signOut: () => Promise<void>,
): AuthInfo {
  return {
    me,
    totpAvailable: state.totp_available,
    captchaAvailable: state.captcha_available,
    provider: state.provider ?? null,
    warnings: state.warnings ?? [],
    refresh,
    signOut,
  };
}

/** The dashboard mounts inside App's own header (its controls, the user
 *  menu); this frame adds only the admin banner above it, at the same width. */
function DashboardFrame({ me, auth }: { me: Me; auth: AuthInfo }) {
  const admin = me.access_level === "admin";
  return (
    <>
      {admin && auth.warnings.length > 0 && (
        <div className="mx-auto max-w-6xl px-4 pt-5 sm:px-6">
          <WarningBanner warnings={auth.warnings} />
        </div>
      )}
      <App />
    </>
  );
}

/** The frame every signed-in page shares: brand, the user menu, the theme
 *  toggle, and the admin-only warning banner. The dashboard renders inside this
 *  frame; its own header keeps its controls. */
function PageFrame({ me, auth, children }: { me: Me; auth: AuthInfo; children: React.ReactNode }) {
  return (
    <div className="mx-auto max-w-6xl px-4 pt-5 pb-12 sm:px-6">
      <header className="mb-6 flex flex-wrap items-center gap-x-4 gap-y-3">
        <a href="/" className="flex items-center gap-2.5">
          <RadarMark />
          <span className="text-lg font-semibold tracking-tight">FlakeRadar</span>
        </a>
        <div className="ml-auto flex items-center gap-2">
          <ThemeToggle />
          <UserMenu me={me} onSignOut={() => void auth.signOut()} />
        </div>
      </header>
      {me.access_level === "admin" && <WarningBanner warnings={auth.warnings} />}
      {children}
    </div>
  );
}

/** The admin banners: stored 2FA secrets cannot be read, enabled Trackers are
 *  failing, or no active local admin exists while provider login is configured.
 *  Each banner is its own alert and several can show at the same time. */
export function WarningBanner({ warnings }: { warnings: AuthInfo["warnings"] }) {
  const unreadable = warnings.find(
    (warning): warning is Extract<AuthWarning, { code: "totp_key_unreadable" }> =>
      warning.code === "totp_key_unreadable",
  );
  const failing = warnings.find(
    (warning): warning is Extract<AuthWarning, { code: "tracker_failing" }> =>
      warning.code === "tracker_failing",
  );
  const noLocalAdmin = warnings.some((warning) => warning.code === "no_local_admin");
  if (!unreadable && !failing && !noLocalAdmin) return null;
  return (
    <div className="mb-4 flex flex-col gap-2">
      {unreadable && <TotpWarning affected={unreadable.affected} />}
      {failing && <TrackerWarning names={failing.trackers} />}
      {noLocalAdmin && <NoLocalAdminWarning />}
    </div>
  );
}

/** The most Tracker names the banner lists before it counts the rest. */
const MAX_NAMED_TRACKERS = 5;

/** "A", "B" and 2 more, naming at most five Trackers. */
function trackerNames(names: string[]): string {
  const shown = names
    .slice(0, MAX_NAMED_TRACKERS)
    .map((name) => `"${name}"`)
    .join(", ");
  const more = names.length - Math.min(names.length, MAX_NAMED_TRACKERS);
  return more > 0 ? `${shown} and ${more} more` : shown;
}

function TotpWarning({ affected }: { affected: number }) {
  return (
    <div
      role="alert"
      className="rounded-lg border border-critical/60 bg-critical/10 px-3.5 py-2.5 text-[13px]"
    >
      <strong>2FA secrets cannot be decrypted.</strong> {affected}{" "}
      {affected === 1 ? "user has" : "users have"} 2FA enabled whose secret the current encryption
      key cannot read; their second factor never verifies. Repair: set FLAKERADAR_ENCRYPTION_KEY (or
      FLAKERADAR_ENCRYPTION_KEY_FILE) to the key those secrets were encrypted with; if the key was
      replaced, also set the old key as FLAKERADAR_ENCRYPTION_KEY_PREVIOUS, so the next start
      re-encrypts every secret under the new key. Each affected user can then turn 2FA off and on
      again, or an admin resets it.
    </div>
  );
}

function TrackerWarning({ names }: { names: string[] }) {
  const single = names.length === 1;
  return (
    <div
      role="alert"
      className="rounded-lg border border-critical/60 bg-critical/10 px-3.5 py-2.5 text-[13px]"
    >
      <strong>
        {single ? "Tracker" : "Trackers"} {trackerNames(names)} {single ? "is" : "are"} failing.
      </strong>{" "}
      Open the{" "}
      <a href="/admin/trackers" className="text-link underline-offset-2 hover:underline">
        Trackers page
      </a>{" "}
      to see the {single ? "error" : "errors"} and test the {single ? "connection" : "connections"}.
    </div>
  );
}

function NoLocalAdminWarning() {
  return (
    <div
      role="alert"
      className="rounded-lg border border-critical/60 bg-critical/10 px-3.5 py-2.5 text-[13px]"
    >
      <strong>No active local admin exists.</strong> Provider login is configured, so a provider
      failure can lock out every admin. Set a password for an admin User to make them a Local User,
      or create an admin User with a password.
    </div>
  );
}

/** The auth pages' shared centered column. */
export function Centered({ children }: { children: React.ReactNode }) {
  return (
    <div className="mx-auto flex min-h-dvh max-w-md flex-col items-center justify-center px-4 py-8">
      <div className="w-full">
        <div className="mb-6 flex items-center justify-center gap-2.5">
          <RadarMark />
          <span className="text-lg font-semibold tracking-tight">FlakeRadar</span>
          <span className="ml-3">
            <ThemeToggle />
          </span>
        </div>
        {children}
      </div>
    </div>
  );
}

/** Same mark as the favicon: a sweep ring around a contact. */
export function RadarMark() {
  return (
    <svg width="22" height="22" viewBox="0 0 16 16" aria-hidden className="text-signal">
      <circle
        cx="8"
        cy="8"
        r="6.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.25"
        opacity="0.45"
      />
      <circle
        cx="8"
        cy="8"
        r="3.75"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.25"
        opacity="0.7"
      />
      <circle cx="8" cy="8" r="1.6" fill="currentColor" />
    </svg>
  );
}
