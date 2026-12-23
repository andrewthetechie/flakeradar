// The account sections: 2FA (unavailable / off / enabled), sessions (list,
// end, the current one marked), and activity (rows and pagination).
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AccountPage } from "./AccountPage";
import { ActivitySection } from "./ActivitySection";
import { SessionsSection } from "./SessionsSection";
import { TotpSection } from "./TotpSection";
import { AuthContext, type AuthInfo } from "./AuthContext";
import { aMe } from "../test/authStub";
import { jsonResponse, stubAuthFetch } from "../test/authStub";

afterEach(() => vi.unstubAllGlobals());

function authInfo(overrides: Partial<AuthInfo> = {}): AuthInfo {
  return {
    me: aMe(),
    totpAvailable: true,
    captchaAvailable: true,
    provider: null,
    warnings: [],
    refresh: vi.fn(async () => {}),
    signOut: vi.fn(async () => {}),
    ...overrides,
  };
}

function renderTotp(info = authInfo()) {
  render(
    <AuthContext.Provider value={info}>
      <TotpSection />
    </AuthContext.Provider>,
  );
  return info;
}

const QR_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" width="10"><rect width="10" height="10"/></svg>';

describe("SessionsSection and MCP clients", () => {
  it("says that ending a session leaves MCP clients connected, and where to end them", async () => {
    stubAuthFetch([["/api/account/sessions", () => jsonResponse(200, { items: [] })]]);
    render(<SessionsSection />);
    expect(
      await screen.findByText(/MCP clients stay connected\. Disconnect them under MCP clients/),
    ).toBeInTheDocument();
  });
});

describe("TotpSection", () => {
  it("collapses to one line with the reason when the server has no encryption key", () => {
    renderTotp(authInfo({ totpAvailable: false }));
    expect(screen.getByText(/Not available/)).toHaveTextContent(
      "FLAKERADAR_ENCRYPTION_KEY or FLAKERADAR_ENCRYPTION_KEY_FILE",
    );
    expect(screen.queryByLabelText("Current password")).toBeNull();
  });

  it("sets up: password, QR as an img data URI, manual key, confirm, recovery codes once", async () => {
    const user = userEvent.setup();
    const refresh = vi.fn(async () => {});
    stubAuthFetch([
      [
        "/api/account/totp/confirm",
        () => jsonResponse(200, { recovery_codes: ["aaaa-bbbb-cccc", "dddd-eeee-ffff"] }),
      ],
      [
        "/api/account/totp/start",
        () =>
          jsonResponse(200, {
            secret: "ABCDEF234567",
            otpauth_uri: "otpauth://totp/x",
            qr_svg: QR_SVG,
          }),
      ],
    ]);
    renderTotp(authInfo({ refresh, me: aMe({ totp_enabled: false }) }));
    expect(
      screen.getByText(/signs out your other sessions and disconnects your MCP clients/i),
    ).toBeInTheDocument();
    await user.type(screen.getByLabelText("Current password"), "pw");
    await user.click(screen.getByRole("button", { name: "Set up 2FA" }));
    // start answered; the QR step renders the svg as an img data URI — never raw.
    const qr = await screen.findByRole("img", { name: /QR code/ });
    expect(qr.getAttribute("src")?.startsWith("blob:")).toBe(true);
    expect(qr.getAttribute("src")).not.toContain("data:");
    expect(qr.getAttribute("src")).not.toContain("ABCDEF234567");
    expect(document.body.textContent).not.toContain("<svg");
    expect(screen.getByText(/Manual key|Scan with your authenticator/)).toBeInTheDocument();

    await user.type(screen.getByLabelText("Code from the app"), "123456");
    await user.click(screen.getByRole("button", { name: "Confirm" }));
    const once = await screen.findByText("Recovery codes");
    expect(once).toBeInTheDocument();
    expect(screen.getByText(/other sessions and MCP clients have ended/i)).toBeInTheDocument();
    expect(
      screen.getByText("Shown once. Store it now — it cannot be displayed again."),
    ).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Download" })).toHaveAttribute(
      "download",
      "flakeradar-recovery-codes.txt",
    );
    await user.click(screen.getByRole("button", { name: "I saved my codes" }));
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledOnce());
  });

  it("announces a refused confirm code", async () => {
    const user = userEvent.setup();
    stubAuthFetch([
      ["/api/account/totp/confirm", () => jsonResponse(400, { detail: "Wrong code." })],
      [
        "/api/account/totp/start",
        () =>
          jsonResponse(200, {
            secret: "ABCDEF",
            otpauth_uri: "otpauth://totp/x",
            qr_svg: QR_SVG,
          }),
      ],
    ]);
    renderTotp();
    await user.type(screen.getByLabelText("Current password"), "pw");
    await user.click(screen.getByRole("button", { name: "Set up 2FA" }));
    await screen.findByRole("img", { name: /QR code/ });
    await user.type(screen.getByLabelText("Code from the app"), "000000");
    await user.click(screen.getByRole("button", { name: "Confirm" }));
    await vi.waitFor(() => expect(screen.getByText("Wrong code.")).toBeInTheDocument());
  });

  it("disables with the current password and refreshes", async () => {
    const user = userEvent.setup();
    const refresh = vi.fn(async () => {});
    stubAuthFetch([["/api/account/totp/disable", () => new Response(null, { status: 204 })]]);
    renderTotp(authInfo({ refresh, me: aMe({ totp_enabled: true }) }));
    expect(screen.getByText("On — codes required at sign-in.")).toBeInTheDocument();
    await user.type(screen.getByLabelText("Current password"), "pw");
    await user.click(screen.getByRole("button", { name: "Turn off 2FA" }));
    await vi.waitFor(() => expect(refresh).toHaveBeenCalledOnce());
  });

  it("announces a refused disable password", async () => {
    const user = userEvent.setup();
    stubAuthFetch([
      ["/api/account/totp/disable", () => jsonResponse(400, { detail: "Wrong password." })],
    ]);
    renderTotp(authInfo({ me: aMe({ totp_enabled: true }) }));
    await user.type(screen.getByLabelText("Current password"), "nope");
    await user.click(screen.getByRole("button", { name: "Turn off 2FA" }));
    await vi.waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Wrong password."));
  });
});

describe("SessionsSection", () => {
  const sessions = {
    items: [
      {
        id: 1,
        created_at: "2026-07-20T08:00:00Z",
        last_seen_at: "2026-07-21T08:00:00Z",
        ip: "10.0.0.2",
        user_agent: "Chrome",
        current: false,
      },
      {
        id: 2,
        created_at: "2026-07-21T07:00:00Z",
        last_seen_at: "2026-07-21T09:00:00Z",
        ip: "10.0.0.1",
        user_agent: "Firefox",
        current: true,
      },
    ],
  };

  it("lists sessions, marks the current one, and ends one through the confirm", async () => {
    const user = userEvent.setup();
    let ended = 0;
    stubAuthFetch([
      // The specific prefix first: the list route would swallow the DELETE.
      [
        "/api/account/sessions/1",
        () => {
          ended++;
          return new Response(null, { status: 204 });
        },
      ],
      [
        "/api/account/sessions",
        () => {
          if (ended === 0) return jsonResponse(200, sessions);
          return jsonResponse(200, { items: sessions.items.filter((s) => s.id !== 1) });
        },
      ],
    ]);
    render(<SessionsSection />);
    expect(await screen.findByText("Chrome")).toBeInTheDocument();
    expect(screen.getByText("this session")).toBeInTheDocument();
    const endButtons = screen.getAllByRole("button", { name: /End session signed in at/ });
    await user.click(endButtons[0]!);
    const dialog = await screen.findByRole("dialog", { name: "End this session" });
    expect(dialog).toHaveTextContent("signed in at");
    await user.click(screen.getByRole("button", { name: "End session" }));
    await vi.waitFor(() => expect(ended).toBe(1));
    await vi.waitFor(() => expect(screen.queryByText("Chrome")).toBeNull());
  });

  it("announces a failed end", async () => {
    const user = userEvent.setup();
    stubAuthFetch([
      // Specific prefix first; the 404 detail lands in the dialog.
      ["/api/account/sessions/1", () => jsonResponse(404, { detail: "No such session." })],
      ["/api/account/sessions", () => jsonResponse(200, sessions)],
    ]);
    render(<SessionsSection />);
    await screen.findByText("Chrome");
    const endButtons = screen.getAllByRole("button", { name: /End session signed in at/ });
    await user.click(endButtons[0]!);
    await screen.findByRole("dialog", { name: "End this session" });
    await user.click(screen.getByRole("button", { name: "End session" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("dialog", { name: "End this session" })).toHaveTextContent(
        "No such session.",
      ),
    );
  });
});

describe("AccountPage", () => {
  const ownReads: Array<[string, () => Response]> = [
    ["/api/account/sessions", () => jsonResponse(200, { items: [] })],
    ["/api/account/mcp-clients", () => jsonResponse(200, { items: [] })],
    ["/api/account/activity", () => jsonResponse(200, { items: [], total: 0 })],
  ];

  it("shows the password and 2FA sections for a Local User", async () => {
    stubAuthFetch([...ownReads]);
    render(
      <AuthContext.Provider value={authInfo()}>
        <AccountPage />
      </AuthContext.Provider>,
    );
    expect(await screen.findByRole("heading", { name: "Password" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Two-factor authentication" })).toBeInTheDocument();
  });

  it("hides the password, 2FA and recovery-code sections for a Federated User", async () => {
    stubAuthFetch([...ownReads]);
    render(
      <AuthContext.Provider value={authInfo({ me: aMe({ login_method: "federated" }) })}>
        <AccountPage />
      </AuthContext.Provider>,
    );
    expect(await screen.findByText(/You are a Federated User/)).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Password" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "Two-factor authentication" })).toBeNull();
    expect(screen.queryByLabelText("Current password")).toBeNull();
    expect(screen.getByText("Sessions")).toBeInTheDocument();
  });
});

describe("ActivitySection", () => {
  it("lists the user's own audit events and marks denied outcomes", async () => {
    stubAuthFetch([
      [
        "/api/account/activity",
        () => {
          return jsonResponse(200, {
            items: [
              {
                id: 1,
                at: "2026-07-21T09:00:00Z",
                caller_kind: "user",
                caller_name: "ada",
                client_name: "mcp-agent",
                action: "issue.link",
                outcome: "ok",
                ip: "10.0.0.1",
              },
              {
                id: 2,
                at: "2026-07-20T09:00:00Z",
                caller_kind: "user",
                caller_name: "ada",
                client_name: null,
                action: "login",
                outcome: "denied",
                ip: "10.0.0.9",
              },
            ],
            total: 2,
          });
        },
      ],
    ]);
    render(<ActivitySection />);
    expect(await screen.findByText("issue.link")).toBeInTheDocument();
    expect(screen.getByText("mcp-agent")).toBeInTheDocument();
    expect(screen.getByText("denied")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Next/ })).toBeNull(); // 2 < page size
  });

  it("pages by limit/offset", async () => {
    const user = userEvent.setup();
    const requests: string[] = [];
    stubAuthFetch([
      [
        "/api/account/activity",
        () => {
          requests.push("activity");
          return jsonResponse(200, {
            items: [
              {
                id: 1,
                at: "2026-07-21T09:00:00Z",
                caller_kind: "user",
                caller_name: "ada",
                client_name: null,
                action: "login",
                outcome: "ok",
                ip: null,
              },
            ],
            total: 25,
          });
        },
      ],
    ]);
    render(<ActivitySection />);
    await screen.findByText("login");
    await user.click(screen.getByRole("button", { name: /Next/ }));
    await vi.waitFor(() => expect(requests.length).toBe(2));
  });

  it("announces a failed read", async () => {
    stubAuthFetch([["/api/account/activity", () => jsonResponse(500, { detail: "db down" })]]);
    render(<ActivitySection />);
    await vi.waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("db down"));
  });
});
