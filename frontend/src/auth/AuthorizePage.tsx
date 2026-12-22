// The MCP approval page (/oauth/authorize?<the client's query>). Signed-out
// visitors sign in first and come back to this exact path and query (the
// shell's return-target rule). The page asks the API what the request is,
// shows the client and what it wants, and sends one decision — the request_id
// is single-use, so the buttons refuse a second submission. The redirect the
// server answers with is checked once more here before the browser is handed
// to it; a private app scheme leaves this page open, so it then says the tab
// can be closed.
import { useCallback, useEffect, useRef, useState } from "react";
import { breakable } from "../breakable";
import {
  ApiRequestError,
  fetchAuthorize,
  postAuthorizeDecision,
  type AuthorizeAnswer,
} from "./api";
import { useAuth } from "./AuthContext";
import { Centered } from "./Root";
import { assign, isRefusedScheme, isWebUrl } from "./redirect";
import { useDecisionGuard } from "./useDecisionGuard";

/** What happened after a decision was clicked. `working` keeps the card with
 *  the buttons down; `sent` means the answer was delivered to the browser —
 *  `canClose` marks an app scheme, which leaves this tab open. */
type Outcome =
  | { kind: "working" }
  | { kind: "refused"; detail: string }
  | { kind: "failed"; detail: string }
  | { kind: "sent"; canClose: boolean };

export function AuthorizePage() {
  const { me } = useAuth();
  // The client's own query, passed through untouched.
  const query = useRef<string>("");
  const [answer, setAnswer] = useState<AuthorizeAnswer | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  // Write access asks the User to choose; read-only is the safe default.
  const [accessChoice, setAccessChoice] = useState<"read" | "full">("read");
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  // The double-submission guard: one decision per request_id, set before the
  // first send and never cleared — the request_id would not survive a retry.
  const decided = useRef(false);
  const guardReady = useDecisionGuard();

  useEffect(() => {
    query.current = window.location.search.replace(/^\?/, "");
    let cancelled = false;
    fetchAuthorize(query.current)
      .then((answer) => {
        if (cancelled) return;
        setAnswer(answer);
      })
      .catch((e) => {
        if (!cancelled) setLoadError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const decide = useCallback(
    async (decision: "approve" | "deny") => {
      if (decided.current || answer?.kind !== "ok") return;
      decided.current = true;
      setOutcome({ kind: "working" });
      try {
        const { redirect_to } = await postAuthorizeDecision(
          answer.request_id,
          decision,
          decision === "approve" ? accessChoice === "read" : true,
        );
        // Second line of defense behind the server's redirect_uri rules.
        if (isRefusedScheme(redirect_to)) {
          decided.current = false;
          setOutcome({
            kind: "refused",
            detail: "The server returned a redirect this page refuses to open.",
          });
          return;
        }
        assign(redirect_to);
        // A web URL navigates away; an app scheme (cursor://, a private
        // scheme) hands off to the OS and leaves this tab where it is.
        setOutcome({ kind: "sent", canClose: !isWebUrl(redirect_to) });
      } catch (e) {
        decided.current = false;
        setOutcome({
          kind: "failed",
          detail: e instanceof ApiRequestError ? e.detail : String(e),
        });
      }
    },
    [answer, accessChoice],
  );

  if (loadError) {
    return (
      <Centered>
        <p role="alert" className="text-sm">
          Could not reach the FlakeRadar API ({loadError}).
        </p>
      </Centered>
    );
  }

  if (answer == null) {
    return (
      <Centered>
        <p className="animate-pulse text-sm text-muted" role="status">
          Loading the sign-in request…
        </p>
      </Centered>
    );
  }

  if (answer.kind === "unavailable") {
    return (
      <Centered>
        <main>
          <h1 tabIndex={-1} className="text-base font-semibold">
            MCP sign-in unavailable
          </h1>
          <p className="mt-2 text-sm text-text-2">
            MCP sign-in is unavailable: FLAKERADAR_PUBLIC_URL must be set to an https URL, or http
            on localhost.
          </p>
        </main>
      </Centered>
    );
  }

  if (answer.kind === "invalid") {
    // Shown, and never redirected: a 400 means there is nothing to approve.
    return (
      <Centered>
        <main>
          <h1 tabIndex={-1} className="text-base font-semibold">
            Sign-in request not valid
          </h1>
          <p
            role="alert"
            className="mt-3 rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
          >
            {answer.detail}
          </p>
          <p className="mt-2 text-xs text-muted">
            Start again from the app that sent you here. Nothing was approved.
          </p>
        </main>
      </Centered>
    );
  }

  const client = answer.client;
  const writeWanted = answer.requested === "write" && answer.can_write;
  const readOnlyForced = answer.requested === "read" || !answer.can_write;
  const readOnlyChosen = readOnlyForced || accessChoice === "read";
  // Open while no decision is in flight or delivered; a failed or refused
  // attempt re-opens the buttons so the user can retry or deny instead.
  const decisionsOpen = outcome == null || outcome.kind === "failed" || outcome.kind === "refused";

  return (
    <Centered>
      <main>
        <h1 tabIndex={-1} className="text-base font-semibold">
          {decisionSent(outcome) ? "Decision sent" : "Authorize client"}
        </h1>
        <p className="mt-1 text-xs text-muted">
          Signed in as <strong>{me.username}</strong>.
        </p>

        {decisionSent(outcome) ? (
          <p role="status" className="mt-3 text-sm text-text-2">
            The decision was sent. You can return to the application.
          </p>
        ) : (
          <>
            <div className="mt-4 rounded-lg border border-line bg-surface px-4 py-4">
              {/* The client name is untrusted text: rendered as text, wrapped,
                  and visually capped. */}
              <h2 className="text-[15px] font-semibold leading-snug">
                <span className="line-clamp-2 [overflow-wrap:anywhere]">{client.name}</span>
              </h2>
              {client.verified_by_metadata && (
                <p className="mt-1 text-xs text-muted [overflow-wrap:anywhere]">
                  Published by <span className="font-mono text-text">{hostOf(client.id)}</span>. The
                  client chose this name.
                </p>
              )}
              {!client.verified_by_metadata && (
                <p className="mt-1 text-xs text-signal">
                  This client's name is unverified — it did not come from the client's metadata
                  document. Check the redirect address before approving.
                </p>
              )}
              <dl className="mt-3 flex flex-col gap-1.5 text-[13px]">
                <div className="flex flex-wrap gap-x-2">
                  <dt className="text-muted">Redirects to</dt>
                  <dd className="font-mono [overflow-wrap:anywhere]">{client.redirect_host}</dd>
                </div>
                {client.uri && (
                  <div className="flex flex-wrap gap-x-2">
                    <dt className="text-muted">Home page</dt>
                    <dd className="font-mono [overflow-wrap:anywhere]">{breakable(client.uri)}</dd>
                  </div>
                )}
                <div className="flex flex-wrap gap-x-2">
                  <dt className="text-muted">Access requested</dt>
                  <dd>{describeAccess(answer.requested, answer.can_write)}</dd>
                </div>
              </dl>

              <fieldset className="mt-4">
                <legend className="text-xs text-text-2">Access</legend>
                <div className="mt-1 flex flex-col gap-1.5 text-xs text-text-2">
                  <label className="flex items-start gap-2">
                    <input
                      type="radio"
                      name="authorize-access"
                      className="mt-0.5 size-3.5 accent-(--signal)"
                      checked={readOnlyChosen}
                      disabled={readOnlyForced}
                      onChange={() => setAccessChoice("read")}
                    />
                    <span>
                      Read only
                      {readOnlyForced && (
                        <span className="block text-muted">
                          {answer.requested === "read"
                            ? "The client asked only for read access."
                            : "Your account cannot write, so this client can only read."}
                        </span>
                      )}
                    </span>
                  </label>
                  <label className="flex items-start gap-2">
                    <input
                      type="radio"
                      name="authorize-access"
                      className="mt-0.5 size-3.5 accent-(--signal)"
                      checked={writeWanted && accessChoice === "full"}
                      disabled={readOnlyForced}
                      onChange={() => setAccessChoice("full")}
                    />
                    <span>Full access</span>
                  </label>
                </div>
                {writeWanted && accessChoice === "full" && (
                  <p className="mt-2 text-[11px] text-muted">
                    Full access adds MCP write tools (quarantine is not one of them).
                  </p>
                )}
              </fieldset>
            </div>

            {outcome?.kind === "failed" && (
              <p
                role="alert"
                className="mt-3 rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
              >
                {outcome.detail}
              </p>
            )}
            {outcome?.kind === "refused" && (
              <p
                role="alert"
                className="mt-3 rounded-md border border-critical/60 bg-critical/10 px-3 py-2 text-[13px]"
              >
                {outcome.detail}
              </p>
            )}

            {!guardReady && (
              <p id="decision-guard-reason" className="mt-3 text-xs text-muted">
                Approve and Deny stay disabled until this page has been visible and focused for one
                second and you move the pointer or press a key.
              </p>
            )}

            {/* One decision per request_id: both buttons go down together the
                moment either is clicked, and stay down. */}
            <div className="mt-4 flex justify-end gap-2">
              <button
                type="button"
                className="btn py-1.5 text-sm"
                disabled={!decisionsOpen || !guardReady}
                aria-describedby={guardReady ? undefined : "decision-guard-reason"}
                onClick={() => void decide("deny")}
              >
                Deny
              </button>
              <button
                type="button"
                className="btn border-(--status-good)/60 py-1.5 text-sm text-good disabled:hover:border-(--status-good)/60 disabled:hover:text-good"
                disabled={!decisionsOpen || !guardReady}
                aria-describedby={guardReady ? undefined : "decision-guard-reason"}
                onClick={() => void decide("approve")}
              >
                {outcome?.kind === "working" ? "Sending…" : "Approve"}
              </button>
            </div>
          </>
        )}

        {outcome?.kind === "sent" && outcome.canClose && (
          <p
            role="status"
            className="mt-3 rounded-md border border-line bg-surface px-3 py-2 text-[13px]"
          >
            The application has been handed off to your device. This page can be closed.
          </p>
        )}
      </main>
    </Centered>
  );
}

/** The host of a metadata client's `client_id`, which is its document's URL.
 *  The URL parser spells a lookalike name in punycode. */
function hostOf(clientId: string): string {
  return URL.canParse(clientId) ? new URL(clientId).host : clientId;
}

function decisionSent(outcome: Outcome | null): boolean {
  return outcome?.kind === "sent";
}

/** What the access means, in words. */
function describeAccess(requested: "read" | "write", canWrite: boolean): string {
  if (requested === "read" || !canWrite) {
    return "read-only access to your Repos' flaky-test data.";
  }
  return "read access, plus MCP write tools (quarantine is not one of them).";
}
